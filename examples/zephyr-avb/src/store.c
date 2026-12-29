/* Keeps what avb_save() is given in the flash's `storage_partition`, if the board has one. */

#include <errno.h>
#include <zephyr/kernel.h>

#include "avb.h"

#if defined(CONFIG_ZMS)

#include <zephyr/drivers/flash.h>
#include <zephyr/kvss/zms.h>
#include <zephyr/storage/flash_map.h>

#define STORE storage_partition

/* Erasing some flash stops everything for as long as that takes, which sound would not survive. So if
 * there is not much room left, this is done now, before there is any. */
static void make_room(struct zms_fs *fs)
{
	const ssize_t left = zms_active_sector_free_space(fs);
	const int error = left < 0 ? (int)left : left < fs->sector_size / 2 ? zms_sector_use_next(fs) : 0;

	if (error != 0) {
		printk("there may be little room for what is to be kept: %d\n", error);
	}
}

/* Null if it cannot be used. Everything here is on the one thread. */
static struct zms_fs *store(void)
{
	static struct zms_fs fs;
	static int error = -EAGAIN;

	if (error == -EAGAIN) {
		struct flash_pages_info page;

		fs.flash_device = PARTITION_DEVICE(STORE);
		fs.offset = PARTITION_OFFSET(STORE);
		error = device_is_ready(fs.flash_device)
				? flash_get_page_info_by_offs(fs.flash_device, fs.offset, &page)
				: -ENODEV;
		if (error == 0) {
			fs.sector_size = page.size;
			fs.sector_count = PARTITION_SIZE(STORE) / page.size;
			error = zms_mount(&fs);
		}
		if (error != 0) {
			printk("nothing will be kept for the next start: %d\n", error);
		} else {
			make_room(&fs);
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
