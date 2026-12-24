/* What the Rust side needs of Zephyr, much of which is inline functions and macros that
 * only C can use. Anything that can fail returns a negated errno. */

#include <errno.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <zephyr/kernel.h>
#include <zephyr/net/hostname.h>
#include <zephyr/net/mdns_responder.h>
#include <zephyr/net/net_if.h>
#include <zephyr/net/socket.h>

void ferroca_main(void);

struct port_address {
	uint32_t ip;
	uint16_t port;
};

static struct sockaddr_in to_sockaddr(struct port_address address)
{
	return (struct sockaddr_in){
		.sin_family = AF_INET,
		.sin_addr.s_addr = htonl(address.ip),
		.sin_port = htons(address.port),
	};
}

static int result(int value)
{
	return value < 0 ? -errno : value;
}

void *port_alloc(size_t size, size_t align)
{
	return aligned_alloc(align, ROUND_UP(size, align));
}

void port_free(void *memory)
{
	free(memory);
}

void port_print(const uint8_t *text, size_t len)
{
	printk("%.*s", (int)len, (const char *)text);
}

void port_panic(void)
{
	k_panic();
}

int64_t port_uptime_ms(void)
{
	return k_uptime_get();
}

/* A socket bound to a port, and listening if it is a stream. */
int port_bind(bool stream, uint16_t port)
{
	struct sockaddr_in address = to_sockaddr((struct port_address){INADDR_ANY, port});
	int fd = zsock_socket(AF_INET, stream ? SOCK_STREAM : SOCK_DGRAM,
			      stream ? IPPROTO_TCP : IPPROTO_UDP);

	if (fd < 0) {
		return -errno;
	}
	/* a connection can go between being polled and accepted, and accept() then wait */
	zsock_fcntl(fd, ZVFS_F_SETFL, ZVFS_O_NONBLOCK);
	if (zsock_bind(fd, (struct sockaddr *)&address, sizeof(address)) < 0 ||
	    (stream && zsock_listen(fd, 4) < 0)) {
		int error = -errno;

		zsock_close(fd);
		return error;
	}
	return fd;
}

int port_accept(int fd)
{
	int accepted = zsock_accept(fd, NULL, NULL);
	int on = 1;

	if (accepted >= 0) {
		zsock_setsockopt(accepted, IPPROTO_TCP, TCP_NODELAY, &on, sizeof(on));
	}
	return result(accepted);
}

int port_recv(int fd, uint8_t *buffer, size_t len, struct port_address *from)
{
	struct sockaddr_in address = {0};
	socklen_t address_len = sizeof(address);
	int count = zsock_recvfrom(fd, buffer, len, ZSOCK_MSG_DONTWAIT,
				   from == NULL ? NULL : (struct sockaddr *)&address,
				   from == NULL ? NULL : &address_len);

	if (from != NULL) {
		from->ip = ntohl(address.sin_addr.s_addr);
		from->port = ntohs(address.sin_port);
	}
	return result(count);
}

int port_send(int fd, const uint8_t *data, size_t len, const struct port_address *to)
{
	struct sockaddr_in address;

	if (to == NULL) {
		return result(zsock_send(fd, data, len, ZSOCK_MSG_DONTWAIT));
	}
	address = to_sockaddr(*to);
	return result(zsock_sendto(fd, data, len, ZSOCK_MSG_DONTWAIT,
				   (struct sockaddr *)&address, sizeof(address)));
}

int port_poll(struct zsock_pollfd *fds, int count, int timeout_ms)
{
	return result(zsock_poll(fds, count, timeout_ms));
}

void port_close(int fd)
{
	zsock_close(fd);
}

/* Has the network's first interface's address, or zeros. */
void port_get_mac(uint8_t mac[6])
{
	const struct net_linkaddr *address = net_if_get_link_addr(net_if_get_default());

	memset(mac, 0, 6);
	if (address != NULL && address->len == 6) {
		memcpy(mac, address->addr, 6);
	}
}

/* Has the mDNS responder answer for an OCA device. It keeps `name` and `text`. */
int port_advertise(const char *name, const uint8_t *text, size_t text_size, uint16_t port)
{
#ifdef CONFIG_MDNS_RESPONDER_DNS_SD
	static uint16_t port_in_order;
	static struct dns_sd_rec record;

	port_in_order = htons(port);
	record = (struct dns_sd_rec){
		.instance = name,
		.service = "_oca",
		.proto = "_tcp",
		.domain = "local",
		.text = (const char *)text,
		.text_size = text_size,
		.port = &port_in_order,
	};
	/* Zephyr says that a service is at the host of the same name, so that has to be this */
	int result = net_hostname_set(name, strlen(name));

	return result < 0 ? result : mdns_responder_set_ext_records(&record, 1);
#else
	return -ENOTSUP;
#endif
}

int main(void)
{
	ferroca_main();
	return 0;
}
