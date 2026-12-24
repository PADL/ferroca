cmake_minimum_required(VERSION 3.20.0)
list(APPEND ZEPHYR_EXTRA_MODULES ${CMAKE_CURRENT_LIST_DIR}/../..)
set(EXTRA_DTC_OVERLAY_FILE ${CMAKE_CURRENT_LIST_DIR}/../simulated/board.overlay)
set(EXTRA_CONF_FILE ${CMAKE_CURRENT_LIST_DIR}/../simulated/board.conf)
find_package(Zephyr REQUIRED HINTS $ENV{ZEPHYR_BASE})
project(ferroca_sound_test C)

target_sources(app PRIVATE src/main.c)
