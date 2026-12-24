/* What the AES67 stack's headers mention of POSIX sockets, which the C library for boards does
 * not have. Nothing here calls any of it: platform.cpp has Zephyr's sockets instead. If something
 * did, it would not link, as none of these functions exist. */

#pragma once

#include <stddef.h>
#include <stdint.h>
#include <sys/types.h>

typedef uint32_t socklen_t;
typedef uint32_t in_addr_t;

struct in_addr {
	in_addr_t s_addr;
};
struct in6_addr {
	uint8_t s6_addr[16];
};
struct sockaddr {
	uint16_t sa_family;
	char sa_data[14];
};
struct sockaddr_in {
	uint16_t sin_family;
	uint16_t sin_port;
	struct in_addr sin_addr;
	uint8_t sin_zero[8];
};
struct sockaddr_in6 {
	uint16_t sin6_family;
	uint16_t sin6_port;
	uint32_t sin6_flowinfo;
	struct in6_addr sin6_addr;
	uint32_t sin6_scope_id;
};
struct sockaddr_storage {
	uint16_t ss_family;
	uint8_t ss_data[126];
};
struct ip_mreq {
	struct in_addr imr_multiaddr;
	struct in_addr imr_interface;
};
struct ip_mreqn {
	struct in_addr imr_multiaddr;
	struct in_addr imr_address;
	int imr_ifindex;
};
struct group_source_req {
	uint32_t gsr_interface;
	struct sockaddr_storage gsr_group;
	struct sockaddr_storage gsr_source;
};
struct in_pktinfo {
	int ipi_ifindex;
	struct in_addr ipi_spec_dst;
	struct in_addr ipi_addr;
};
struct iovec {
	void *iov_base;
	size_t iov_len;
};
struct msghdr {
	void *msg_name;
	socklen_t msg_namelen;
	struct iovec *msg_iov;
	size_t msg_iovlen;
	void *msg_control;
	size_t msg_controllen;
	int msg_flags;
};
struct cmsghdr {
	size_t cmsg_len;
	int cmsg_level;
	int cmsg_type;
};
struct ifaddrs {
	struct ifaddrs *ifa_next;
	char *ifa_name;
	unsigned int ifa_flags;
	struct sockaddr *ifa_addr;
	struct sockaddr *ifa_netmask;
};
struct ifreq {
	char ifr_name[16];
	int ifr_flags;
	int ifr_ifindex;
	void *ifr_data;
};
/* a link's address, as systems other than Linux have it */
struct sockaddr_dl {
	uint8_t sdl_nlen;
	uint8_t sdl_alen;
	char sdl_data[12];
};
#define LLADDR(address) ((address)->sdl_data + (address)->sdl_nlen)
struct pollfd {
	int fd;
	short events;
	short revents;
};

enum { AF_INET = 2, AF_INET6 = 10, AF_LINK = 18 };
enum { SOCK_STREAM = 1, SOCK_DGRAM = 2, SOCK_NONBLOCK = 04000, SOCK_CLOEXEC = 02000000 };
enum { SOL_SOCKET = 1, IPPROTO_IP = 0, IPPROTO_IPV6 = 41 };
enum { MSG_DONTWAIT = 0x40, IFNAMSIZ = 16, IF_NAMESIZE = 16 };
enum { POLLIN = 1, POLLOUT = 4, POLLERR = 8, POLLHUP = 16, POLLNVAL = 32 };

/* its headers ask whether these are defined */
#define INADDR_ANY 0U
#define SO_REUSEADDR 2
#define SO_PRIORITY 12
#define SO_REUSEPORT 15
#define SO_BINDTODEVICE 25
#define SIOCGIFFLAGS 0x8913
#define IFF_UP 0x1
#define IFF_LOOPBACK 0x8
#define IFF_RUNNING 0x40
#define IPDEFTTL 64
#define IP_TOS 1
#define IP_TTL 2
#define IP_PKTINFO 8
#define IP_MULTICAST_IF 32
#define IP_MULTICAST_TTL 33
#define IP_MULTICAST_LOOP 34
#define IP_ADD_MEMBERSHIP 35
#define MCAST_JOIN_SOURCE_GROUP 46
#define IP_MULTICAST_ALL 49
#define IP_UNICAST_IF 50
#define IPV6_UNICAST_HOPS 16
#define IPV6_TCLASS 67
#define IPV6_UNICAST_IF 76
#define CMSG_ALIGN(size) (((size) + sizeof(size_t) - 1) & ~(sizeof(size_t) - 1))
#define CMSG_SPACE(size) (CMSG_ALIGN(size) + CMSG_ALIGN(sizeof(struct cmsghdr)))
#define CMSG_LEN(size) (CMSG_ALIGN(sizeof(struct cmsghdr)) + (size))
#define CMSG_DATA(part) ((unsigned char *)((part) + 1))
#define CMSG_FIRSTHDR(message) ((struct cmsghdr *)(message)->msg_control)
#define CMSG_NXTHDR(message, part) ((void)(message), (void)(part), (struct cmsghdr *)NULL)

#ifdef __cplusplus
extern "C" {
#endif

static inline uint32_t htonl(uint32_t value)
{
	return __builtin_bswap32(value);
}
static inline uint16_t htons(uint16_t value)
{
	return __builtin_bswap16(value);
}
#define ntohl htonl
#define ntohs htons

int socket(int family, int type, int protocol);
int bind(int fd, const struct sockaddr *address, socklen_t size);
int connect(int fd, const struct sockaddr *address, socklen_t size);
int setsockopt(int fd, int level, int option, const void *value, socklen_t size);
ssize_t recvfrom(int fd, void *data, size_t size, int flags, struct sockaddr *from, socklen_t *from_size);
ssize_t send(int fd, const void *data, size_t size, int flags);
int poll(struct pollfd *fds, unsigned long count, int timeout_ms);
int ioctl(int fd, unsigned long request, ...);
int getifaddrs(struct ifaddrs **all);
void freeifaddrs(struct ifaddrs *all);
unsigned int if_nametoindex(const char *name);

#ifdef __cplusplus
}
#endif
