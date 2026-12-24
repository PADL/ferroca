cmake_minimum_required(VERSION 3.20.0)
# the MaaXBoard
list(APPEND ZEPHYR_EXTRA_MODULES ${CMAKE_CURRENT_LIST_DIR}/module)
find_package(Zephyr REQUIRED HINTS $ENV{ZEPHYR_BASE})
project(ferroca_actuators C)

include(port/ferroca.cmake)
ferroca_application(ferroca_zephyr)
