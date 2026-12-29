#include "system.h"

#include <errno.h>
#include <player.h>
#include <string.h>
#include <zephyr/kernel.h>
#include <zephyr/net/net_if.h>
#include <zephyr/net/socket.h>

/* above every other thread but the network's own */
#define AUDIO_PRIORITY K_PRIO_COOP(CONFIG_NUM_COOP_PRIORITIES - 1)
#define AUDIO_PERIOD   K_USEC(CONFIG_FERROCA_AUDIO_PERIOD_US)
#define MOST_SOCKETS 4
#define MOST_GROUPS 4

uint64_t system_ns(void)
{
	static struct k_spinlock lock;
	static uint64_t cycles;
	static uint32_t last;
	k_spinlock_key_t key = k_spin_lock(&lock);
	uint32_t now = k_cycle_get_32();
	uint64_t total;

	cycles += now - last;
	last = now;
	total = cycles;
	k_spin_unlock(&lock, key);
	return k_cyc_to_ns_floor64(total);
}

uint64_t system_ns_and_ticks(uint32_t *ticks)
{
	const unsigned int key = irq_lock();
	const uint64_t now = system_ns();

	*ticks = player_ticks();
	irq_unlock(key);
	return now;
}

void system_get_address(uint8_t address[4], uint8_t *prefix)
{
	struct net_if *iface = net_if_get_default();
	struct in_addr *own = net_if_ipv4_get_global_addr(iface, NET_ADDR_PREFERRED);

	memset(address, 0, 4);
	*prefix = 32;
	if (own != NULL) {
		struct in_addr mask = net_if_ipv4_get_netmask_by_addr(iface, own);

		memcpy(address, own, 4);
		*prefix = POPCOUNT(mask.s_addr);
	}
}

void system_get_mac(uint8_t mac[6])
{
	memcpy(mac, net_if_get_link_addr(net_if_get_default())->addr, 6);
}

void *lock_new(void)
{
	struct k_mutex *lock = malloc(sizeof(*lock));

	if (lock != NULL) {
		k_mutex_init(lock);
	}
	return lock;
}

void lock_free(void *lock)
{
	free(lock);
}

bool lock_take(void *lock, bool is_waiting)
{
	return k_mutex_lock(lock, is_waiting ? K_FOREVER : K_NO_WAIT) == 0;
}

void lock_give(void *lock)
{
	k_mutex_unlock(lock);
}

static K_THREAD_STACK_DEFINE(audio_stack, CONFIG_FERROCA_AUDIO_STACK_SIZE);
static struct k_thread audio_thread;
static struct k_timer audio_timer;
static atomic_t is_stopping;

static void run_audio(void *tick, void *context, void *unused)
{
	k_timer_start(&audio_timer, AUDIO_PERIOD, AUDIO_PERIOD);
	while (!atomic_get(&is_stopping)) {
		k_timer_status_sync(&audio_timer);
		((void (*)(void *))tick)(context);
	}
	k_timer_stop(&audio_timer);
}

void audio_start(void (*tick)(void *context), void *context)
{
	k_timer_init(&audio_timer, NULL, NULL);
	atomic_clear(&is_stopping);
	k_thread_create(&audio_thread, audio_stack, K_THREAD_STACK_SIZEOF(audio_stack), run_audio,
			(void *)tick, context, NULL, AUDIO_PRIORITY, K_FP_REGS, K_NO_WAIT);
	k_thread_name_set(&audio_thread, "audio");
}

void audio_stop(void)
{
	atomic_set(&is_stopping, 1);
	k_thread_join(&audio_thread, K_FOREVER);
}

/* Which groups each socket has joined, as Zephyr does not leave them when one is closed. */
static struct membership {
	int fd;
	int count;
	struct in_addr groups[MOST_GROUPS];
} memberships[MOST_SOCKETS];

static struct sockaddr_in to_sockaddr(const uint8_t address[4], uint16_t port)
{
	struct sockaddr_in result = {.sin_family = AF_INET, .sin_port = htons(port)};

	memcpy(&result.sin_addr, address, 4);
	return result;
}

int udp_join(int fd, const uint8_t group[4])
{
	struct ip_mreqn request = {.imr_ifindex = net_if_get_by_iface(net_if_get_default())};
	struct membership *membership = NULL;

	ARRAY_FOR_EACH_PTR(memberships, one) {
		if (one->count > 0 && one->fd == fd) {
			membership = one;
			break;
		}
		if (one->count == 0 && membership == NULL) {
			membership = one;
		}
	}
	if (membership == NULL || membership->count == MOST_GROUPS) {
		return -ENOMEM;
	}
	memcpy(&request.imr_multiaddr, group, 4);
	if (zsock_setsockopt(fd, IPPROTO_IP, IP_ADD_MEMBERSHIP, &request, sizeof(request)) < 0) {
		return -errno;
	}
	membership->fd = fd;
	membership->groups[membership->count++] = request.imr_multiaddr;
	return 0;
}

int udp_open_receiver(const uint8_t address[4], uint16_t port)
{
	struct sockaddr_in local = to_sockaddr(address, port);
	int fd = zsock_socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
	int on = 1, error = 0;

	if (fd < 0) {
		return -errno;
	}
	(void)zsock_setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &on, sizeof(on));
	/* it can only be bound to a group that the interface is in */
	if (net_ipv4_is_addr_mcast(&local.sin_addr)) {
		error = udp_join(fd, address);
	}
	if (error == 0 && zsock_bind(fd, (struct sockaddr *)&local, sizeof(local)) < 0) {
		error = -errno;
	}
	if (error < 0) {
		udp_close(fd);
		return error;
	}
	return fd;
}

int udp_open_sender(uint8_t ttl, uint8_t dscp)
{
	int fd = zsock_socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
	/* these are of the sizes that Zephyr has them */
	int ttl_option = ttl, off = 0;
	uint8_t tos = dscp << 2;

	if (fd < 0) {
		return -errno;
	}
	if (zsock_setsockopt(fd, IPPROTO_IP, IP_MULTICAST_TTL, &ttl_option, sizeof(int)) < 0 ||
	    zsock_setsockopt(fd, IPPROTO_IP, IP_TTL, &ttl_option, sizeof(int)) < 0 ||
	    zsock_setsockopt(fd, IPPROTO_IP, IP_MULTICAST_LOOP, &off, sizeof(off)) < 0 ||
	    zsock_setsockopt(fd, IPPROTO_IP, IP_TOS, &tos, sizeof(tos)) < 0) {
		int error = -errno;

		zsock_close(fd);
		return error;
	}
#if defined(CONFIG_NET_CONTEXT_TXTIME)
	int on = 1;

	(void)zsock_setsockopt(fd, SOL_SOCKET, SO_TXTIME, &on, sizeof(on));
#endif
	return fd;
}

void udp_close(int fd)
{
	ARRAY_FOR_EACH_PTR(memberships, one) {
		while (one->count > 0 && one->fd == fd) {
			struct ip_mreqn request = {
				.imr_multiaddr = one->groups[--one->count],
				.imr_ifindex = net_if_get_by_iface(net_if_get_default()),
			};

			(void)zsock_setsockopt(fd, IPPROTO_IP, IP_DROP_MEMBERSHIP, &request,
					       sizeof(request));
		}
	}
	zsock_close(fd);
}

int udp_receive(int fd, uint8_t *data, size_t size, uint8_t from[4], uint16_t *port)
{
	struct sockaddr_in address = {0};
	socklen_t length = sizeof(address);
	int count = zsock_recvfrom(fd, data, size, ZSOCK_MSG_DONTWAIT, (struct sockaddr *)&address,
				   &length);

	if (count < 0) {
		return -errno;
	}
	memcpy(from, &address.sin_addr, 4);
	*port = ntohs(address.sin_port);
	return count;
}

bool udp_send(int fd, const uint8_t *data, size_t size, const uint8_t to[4], uint16_t port,
	      uint64_t launch)
{
	struct sockaddr_in address = to_sockaddr(to, port);
	struct iovec part = {.iov_base = (void *)data, .iov_len = size};
	struct msghdr message = {
		.msg_name = &address,
		.msg_namelen = sizeof(address),
		.msg_iov = &part,
		.msg_iovlen = 1,
	};
	union {
		struct cmsghdr header;
		uint8_t space[CMSG_SPACE(sizeof(launch))];
	} control = {0};

	if (launch != 0) {
		message.msg_control = &control;
		message.msg_controllen = sizeof(control);
		control.header.cmsg_len = CMSG_LEN(sizeof(launch));
		control.header.cmsg_level = SOL_SOCKET;
		control.header.cmsg_type = SCM_TXTIME;
		memcpy(CMSG_DATA(&control.header), &launch, sizeof(launch));
	}
	return zsock_sendmsg(fd, &message, ZSOCK_MSG_DONTWAIT) == size;
}

uint32_t system_link_offset(void)
{
	return CONFIG_FERROCA_LINK_OFFSET_US;
}

uint32_t system_most_link_offset(void)
{
	return CONFIG_FERROCA_MOST_LINK_OFFSET_US;
}
