/* What the C++ library expects of a system, and Zephyr leaves out. */

#include <stdint.h>
#include <sys/time.h>
#include <zephyr/irq.h>
#include <zephyr/kernel.h>

/* For std::chrono::system_clock, which the AVB stack only takes for a random seed, and the AES67
 * one to number its sessions. The whole of Zephyr's POSIX layer has one, with headers that hide
 * the C library's. */
int gettimeofday(struct timeval *time, void *zone)
{
	int64_t now = k_uptime_get();

	ARG_UNUSED(zone);
	time->tv_sec = now / MSEC_PER_SEC;
	time->tv_usec = now % MSEC_PER_SEC * USEC_PER_MSEC;
	return 0;
}

/* These processors cannot do what the statusbar stacks do with 64 bits in one go. */

uint64_t __atomic_load_8(const volatile void *value, int order)
{
	unsigned int key = irq_lock();
	uint64_t now = *(const volatile uint64_t *)value;

	irq_unlock(key);
	return now;
}

void __atomic_store_8(volatile void *value, uint64_t now, int order)
{
	unsigned int key = irq_lock();

	*(volatile uint64_t *)value = now;
	irq_unlock(key);
}

uint64_t __atomic_fetch_add_8(volatile void *counter, uint64_t value, int order)
{
	unsigned int key = irq_lock();
	uint64_t old = *(volatile uint64_t *)counter;

	*(volatile uint64_t *)counter = old + value;
	irq_unlock(key);
	return old;
}
