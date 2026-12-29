/* Keeps what avb_save() is given in the flash's `storage_partition`, if the board has one. */

#include <errno.h>
#include <zephyr/kernel.h>

#include "avb.h"

#if defined(CONFIG_ZMS)

#include <zephyr/drivers/flash.h>
#include <zephyr/kvss/zms.h>
#include <zephyr/storage/flash_map.h>

#define PARTITION storage_partition

/* Null if it cannot be used. Everything here is on the one thread. */
static struct zms_fs *store(void)
{
	static struct zms_fs fs;
	static int error = -EAGAIN;

	if (error == -EAGAIN) {
		struct flash_pages_info page;

		fs.flash_device = PARTITION_DEVICE(PARTITION);
		fs.offset = PARTITION_OFFSET(PARTITION);
		error = device_is_ready(fs.flash_device)
				? flash_get_page_info_by_offs(fs.flash_device, fs.offset, &page)
				: -ENODEV;
		if (error == 0) {
			fs.sector_size = page.size;
			fs.sector_count = PARTITION_SIZE(PARTITION) / page.size;
			error = zms_mount(&fs);
		}
		if (error != 0) {
			printk("nothing will be kept for the next start: %d\n", error);
		}
	}
	return error == 0 ? &fs : NULL;
}

void avb_save(uint16_t key, const void *data, size_t len)
{
	struct zms_fs *fs = store();
	/* the same again is not written */
	const ssize_t error = fs == NULL ? 0 : len == 0 ? zms_delete(fs, key) : zms_write(fs, key, data, len);

	if (error < 0) {
		printk("%u was not kept for the next start: %d\n", key, (int)error);
	}
}

bool avb_load(uint16_t key, void *data, size_t len)
{
	struct zms_fs *fs = store();

	return fs != NULL && zms_get_data_length(fs, key) == (ssize_t)len &&
	       zms_read(fs, key, data, len) == (ssize_t)len;
}

#else

void avb_save(uint16_t key, const void *data, size_t len)
{
}

bool avb_load(uint16_t key, void *data, size_t len)
{
	return false;
}

#endif
