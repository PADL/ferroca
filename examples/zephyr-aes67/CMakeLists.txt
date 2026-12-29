cmake_minimum_required(VERSION 3.20.0)
# the simulated PTP clock is the Milan example's
list(APPEND DTS_ROOT ${CMAKE_CURRENT_LIST_DIR}/../zephyr-avb)
# the MaaXBoard, and sound
list(APPEND ZEPHYR_EXTRA_MODULES ${CMAKE_CURRENT_LIST_DIR}/../zephyr/module)
find_package(Zephyr REQUIRED HINTS $ENV{ZEPHYR_BASE})
project(ferroca_aes67 C CXX)

include(../zephyr/port/ferroca.cmake)
ferroca_application(ferroca_zephyr_aes67)

set(STATUSBAR_DIR "$ENV{STATUSBAR_DIR}" CACHE PATH "Where statusbar's core and aes67 are")
set(core ${STATUSBAR_DIR}/core/statusbar)
set(aes67 ${STATUSBAR_DIR}/aes67/padl)
if(NOT EXISTS ${core} OR NOT EXISTS ${aes67})
  message(FATAL_ERROR "STATUSBAR_DIR has to have statusbar's core and aes67 in it")
endif()

# the engine is the Linux example's, but for what it needs of a system
set(engine ../aes67/cpp)
target_include_directories(app PRIVATE src ${engine})
target_include_directories(app SYSTEM PRIVATE ${STATUSBAR_DIR}/core ${STATUSBAR_DIR}/aes67)
target_sources(app PRIVATE
  src/platform.cpp
  src/ptp.c
  src/system.c
  ${engine}/audio.cpp
  ${engine}/engine.cpp
  ${core}/buffer/buffer_error.cpp
  ${core}/ieee/ieee_ethernet.cpp
  ${core}/ip/ip_ipv4.cpp
  ${core}/net/net_error.cpp
  ${aes67}/aes67/aes67_depacketizer.cpp
  ${aes67}/aes67/aes67_error.cpp
  ${aes67}/aes67/aes67_receiver.cpp
  ${aes67}/aes67/aes67_sender.cpp
  ${aes67}/rtp/rtp_error.cpp
  ${aes67}/rtp/rtp_frame.cpp
  ${aes67}/rtp/rtp_header.cpp
  ${aes67}/sap/sap_packet.cpp
  ${aes67}/sap/sap_receiver.cpp
  ${aes67}/sdp/sdp_error.cpp
  ${aes67}/sdp/sdp_parser.cpp
  ${aes67}/sdp/sdp_writer.cpp
)
# Zephyr's PTP stack has no public way of asking it anything: its own sample does this too
target_include_directories(app PRIVATE ${ZEPHYR_BASE}/subsys/net/lib)
if(CONFIG_NATIVE_LIBC)
  target_sources(app PRIVATE ../zephyr-avb/test/clock.c test/simulated.c)
else()
  target_sources(app PRIVATE ../zephyr-avb/src/support.c)
  target_include_directories(app PRIVATE $<$<COMPILE_LANGUAGE:CXX>:${CMAKE_CURRENT_LIST_DIR}/src/unused>)
endif()

# what runs for every packet and every tick of the sound
include(../zephyr/module/fast.cmake)
set(z ${ZEPHYR_BASE}/subsys/net)
ferroca_run_fast(src/platform.cpp src/system.c ${engine}/audio.cpp ${engine}/engine.cpp
  ${aes67}/aes67/aes67_depacketizer.cpp ${aes67}/aes67/aes67_receiver.cpp ${aes67}/aes67/aes67_sender.cpp
  ${aes67}/rtp/rtp_frame.cpp ${aes67}/rtp/rtp_header.cpp
  ${z}/ip/connection.c ${z}/ip/ipv4.c ${z}/ip/net_context.c ${z}/ip/udp.c
  ${z}/lib/sockets/sockets.c ${z}/lib/sockets/sockets_inet.c)
