/* SPDX-License-Identifier: MIT */

/* The LED shines on the button, which is pressed by that. */

#include <zephyr/drivers/gpio.h>
#include <zephyr/drivers/gpio/gpio_emul.h>
#include <zephyr/init.h>
#include <zephyr/kernel.h>

static const struct gpio_dt_spec led = GPIO_DT_SPEC_GET(DT_ALIAS(led0), gpios);
static const struct gpio_dt_spec button = GPIO_DT_SPEC_GET(DT_ALIAS(sw0), gpios);

static void shine(struct k_timer *timer)
{
	ARG_UNUSED(timer);
	/* one is active high, and the other low */
	(void)gpio_emul_input_set(button.port, button.pin, !gpio_emul_output_get(led.port, led.pin));
}

static K_TIMER_DEFINE(timer, shine, NULL);

static int start(void)
{
	k_timer_start(&timer, K_MSEC(10), K_MSEC(10));
	return 0;
}

SYS_INIT(start, APPLICATION, 0);
