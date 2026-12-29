cmake_minimum_required(VERSION 3.20.0)
# the MaaXBoard, and sound
list(APPEND ZEPHYR_EXTRA_MODULES ${CMAKE_CURRENT_LIST_DIR}/../zephyr/module)
find_package(Zephyr REQUIRED HINTS $ENV{ZEPHYR_BASE})
project(ferroca_avb C CXX)

include(../zephyr/port/ferroca.cmake)
ferroca_application(ferroca_zephyr_avb)

set(STATUSBAR_DIR "$ENV{STATUSBAR_DIR}" CACHE PATH "Where statusbar's core and avb are")
set(core ${STATUSBAR_DIR}/core/statusbar)
set(avb ${STATUSBAR_DIR}/avb/statusbar)
if(NOT EXISTS ${core} OR NOT EXISTS ${avb})
  message(FATAL_ERROR "STATUSBAR_DIR has to have statusbar's core and avb in it")
endif()

# what statusbar's own build would generate: this has nowhere to log to
set(STATUSBAR_LOGGING_COMPILED_IN false)
set(generated ${CMAKE_CURRENT_BINARY_DIR}/statusbar)
configure_file(${core}/logging/logging_config.hpp.in
  ${generated}/statusbar/logging/logging_config.hpp @ONLY)

# what samples are made of and kept in is the AES67 example's
set(engine ../aes67/cpp)
# with one Ethernet port, there is no room kept for Milan's secondary network
target_compile_definitions(app PRIVATE STATUSBAR_MAX_AVB_INTERFACES=1)
target_include_directories(app PRIVATE ${engine}
  ${STATUSBAR_DIR}/core ${STATUSBAR_DIR}/avb ${generated})
target_sources(app PRIVATE
  src/audio.c
  src/avb.cpp
  src/model.cpp
  src/packet.c
  src/store.c
  ${core}/buffer/buffer_error.cpp
  ${core}/tsn/tsn_error.cpp
  ${avb}/atdecc/atdecc_acmp.cpp
  ${avb}/atdecc/atdecc_adp.cpp
  ${avb}/atdecc/atdecc_aecp.cpp
  ${avb}/atdecc/atdecc_aem_control_values.cpp
  ${avb}/atdecc/atdecc_aem_descriptor.cpp
  ${avb}/atdecc/atdecc_milan_acmp_listener_sm.cpp
  ${avb}/atdecc/atdecc_milan_acmp_sink.cpp
  ${avb}/atdecc/atdecc_milan_acmp_talker.cpp
  ${avb}/atdecc/atdecc_milan_adp_discovery_sm.cpp
  ${avb}/atdecc/atdecc_milan_mvu_stream_input.cpp
  ${avb}/gptp/gptp_base.cpp
  ${avb}/gptp/gptp_config.cpp
  ${avb}/gptp/gptp_error.cpp
  ${avb}/gptp/gptp_link_delay.cpp
  ${avb}/gptp/gptp_md_pdelay_req.cpp
  ${avb}/gptp/gptp_messages.cpp
  ${avb}/gptp/gptp_port_state_sm.cpp
  ${avb}/gptp/gptp_servo.cpp
  ${avb}/gptp/gptp_slave_port.cpp
  ${avb}/nanoavb/nanoavb_adp.cpp
  ${avb}/nanoavb/nanoavb_aem_blob_writer.cpp
  ${avb}/nanoavb/nanoavb_aem_entity_model.cpp
  ${avb}/nanoavb/nanoavb_base.cpp
  ${avb}/nanoavb/nanoavb_entity.cpp
  ${avb}/nanoavb/nanoavb_srp.cpp
  ${avb}/srp/srp_mrp.cpp
  ${avb}/srp/srp_mrp_applicant_sm.cpp
  ${avb}/srp/srp_mrp_leaveall_sm.cpp
  ${avb}/srp/srp_mrp_participant.cpp
  ${avb}/srp/srp_mrp_periodic_sm.cpp
  ${avb}/srp/srp_mrp_registrar_sm.cpp
  ${avb}/srp/srp_mrp_timers.cpp
  ${avb}/srp/srp_msrp.cpp
  ${avb}/srp/srp_msrp_participant.cpp
  ${avb}/srp/srp_mvrp.cpp
)
if(CONFIG_PTP_CLOCK)
  target_sources(app PRIVATE
    src/clock.c
    src/streams.cpp
    ${engine}/audio.cpp
    ${avb}/avtp/avtp_aaf.cpp
    ${avb}/avtp/avtp_crf.cpp
    ${avb}/avtp/avtp_stream_common.cpp
  )
endif()
if(NOT CONFIG_NATIVE_LIBC)
  target_sources(app PRIVATE src/support.c)
endif()
target_sources_ifdef(CONFIG_PTP_CLOCK_NATIVE app PRIVATE test/clock.c)

# what runs for every frame and every tick of the sound, which is too slow from a flash
if(CONFIG_CODE_DATA_RELOCATION)
  set(z ${ZEPHYR_BASE})
  set(hot
    ${z}/kernel/mem_slab.c ${z}/kernel/msg_q.c ${z}/kernel/mutex.c ${z}/kernel/poll.c
    ${z}/kernel/sched.c ${z}/kernel/sem.c ${z}/kernel/timeout.c ${z}/kernel/timer.c
    ${z}/kernel/work.c ${z}/lib/heap/heap.c
    ${z}/arch/arm/core/cortex_m/exc_exit.c ${z}/arch/arm/core/cortex_m/isr_wrapper.c
    ${z}/arch/arm/core/mpu/arm_core_mpu.c ${z}/arch/arm/core/mpu/arm_mpu.c
    ${z}/drivers/timer/cortex_m_systick.c
    ${z}/drivers/ethernet/eth_nxp_enet.c
    ${z}/drivers/dma/dma_mcux_edma.c ${z}/drivers/i2s/i2s_mcux_sai.c
    ${z}/subsys/net/ip/net_core.c ${z}/subsys/net/ip/net_if.c ${z}/subsys/net/ip/net_pkt.c
    ${z}/subsys/net/ip/net_tc.c ${z}/subsys/net/l2/ethernet/ethernet.c ${z}/lib/net_buf/buf.c
    ${z}/arch/arm/core/cortex_m/swap_helper.S ${z}/arch/arm/core/cortex_m/thread.c
    ${z}/drivers/ptp_clock/ptp_clock_nxp_enet.c
    ${ZEPHYR_HAL_NXP_MODULE_DIR}/mcux/mcux-sdk-ng/drivers/cache/armv7-m7/fsl_cache.c
    ${ZEPHYR_HAL_NXP_MODULE_DIR}/mcux/mcux-sdk-ng/drivers/edma/fsl_edma.c
    ${ZEPHYR_HAL_NXP_MODULE_DIR}/mcux/mcux-sdk-ng/drivers/enet/fsl_enet.c
    ${ZEPHYR_HAL_NXP_MODULE_DIR}/mcux/mcux-sdk-ng/drivers/sai/fsl_sai.c
    ../zephyr/module/launch/launch.c ../zephyr/module/sound/media_clock.c
    ../zephyr/module/sound/player.c ../zephyr/module/sound/position.c ../zephyr/module/sound/rate.c ../zephyr/module/sound/sound.c
    src/audio.c src/clock.c src/packet.c src/streams.cpp ${engine}/audio.cpp
    ${avb}/avtp/avtp_aaf.cpp ${avb}/avtp/avtp_crf.cpp ${avb}/avtp/avtp_stream_common.cpp)
  foreach(file ${hot})
    if(NOT IS_ABSOLUTE ${file})
      set(file ${CMAKE_CURRENT_SOURCE_DIR}/${file})
    endif()
    if(EXISTS ${file})
      zephyr_code_relocate(FILES ${file} LOCATION ITCM_TEXT NOKEEP)
    else()
      message(FATAL_ERROR "there is no ${file} to move")
    endif()
  endforeach()
endif()
