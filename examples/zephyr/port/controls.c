/* What controls.rs has of a board: a codec, by ../module/sound/sound.h, and an LED and a button, by
 * the devicetree's aliases `led0` and `sw0`. A board may have any of them, or none.
 *
 * To open one returns 1, or zero if there is none, or a negated errno. */

#include <errno.h>
#include <math.h>
#include <zephyr/drivers/gpio.h>
#include <zephyr/kernel.h>

#ifdef CONFIG_FERROCA_SOUND
#include <sound.h>
#endif

#define PIN(alias)                                                                                 \
	COND_CODE_1(CONFIG_GPIO, (GPIO_DT_SPEC_GET_OR(DT_ALIAS(alias), gpios, {0})), ({0}))

static const struct gpio_dt_spec led = PIN(led0);
static const struct gpio_dt_spec button = PIN(sw0);

static int open_pin(const struct gpio_dt_spec *pin, gpio_flags_t flags)
{
	if (pin->port == NULL) {
		return 0;
	}
	if (!gpio_is_ready_dt(pin)) {
		return -ENODEV;
	}
	const int error = gpio_pin_configure_dt(pin, flags);

	return error < 0 ? error : 1;
}

int controls_open_led(void)
{
	return open_pin(&led, GPIO_OUTPUT_INACTIVE);
}

void controls_set_led(bool is_lit)
{
	(void)gpio_pin_set_dt(&led, is_lit);
}

int controls_open_button(void)
{
	return open_pin(&button, GPIO_INPUT);
}

bool controls_is_pressed(void)
{
	return gpio_pin_get_dt(&button) > 0;
}

struct controls_sound {
	/* in decibels below full scale, since this was last asked */
	float peaks[2];
	float clock_ppm;
	uint32_t interruptions;
};

#ifdef CONFIG_FERROCA_SOUND
/* the least, the most and the first */
const int controls_gains[] = {SOUND_GAIN_MIN, SOUND_GAIN_MAX, SOUND_GAIN_FIRST};

int controls_open_sound(void)
{
	const int error = sound_open();

	return error < 0 ? error : 1;
}

int controls_set_gain(int half_decibels)
{
	return sound_set_gain(half_decibels);
}

int controls_set_mute(bool is_muted)
{
	return sound_set_mute(is_muted);
}

void controls_get_sound(struct controls_sound *sound, float least_db)
{
	const struct sound_status status = sound_get_status();

	for (size_t channel = 0; channel < ARRAY_SIZE(sound->peaks); channel++) {
		const float peak = (float)sound_take_peak(channel) / (float)INT32_MAX;

		sound->peaks[channel] = peak > 0 ? fmaxf(20 * log10f(peak), least_db) : least_db;
	}
	/* whole ones, or it would never be still */
	sound->clock_ppm = (float)DIV_ROUND_CLOSEST(status.ppb, 1000);
	sound->interruptions = status.interruptions;
}
#else
/* None of these is used but the first function, as there is none. */
const int controls_gains[3];

int controls_open_sound(void)
{
	return 0;
}

int controls_set_gain(int half_decibels)
{
	ARG_UNUSED(half_decibels);
	return -ENODEV;
}

int controls_set_mute(bool is_muted)
{
	ARG_UNUSED(is_muted);
	return -ENODEV;
}

void controls_get_sound(struct controls_sound *sound, float least_db)
{
	ARG_UNUSED(sound);
	ARG_UNUSED(least_db);
}
#endif
