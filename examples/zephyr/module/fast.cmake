# SPDX-License-Identifier: MIT

# Has what runs for every frame, or whenever threads change places, run from the processor's own memory
# if CONFIG_CODE_DATA_RELOCATION is set, as a flash may be too slow for it. That is the application's
# files that this is given, and those of Zephyr's and of the module's that a MaaXBoard RT uses.
function(ferroca_run_fast)
  if(NOT CONFIG_CODE_DATA_RELOCATION)
    return()
  endif()
  set(module ${CMAKE_CURRENT_FUNCTION_LIST_DIR})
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
    ${module}/launch/launch.c ${module}/sound/media_clock.c
    ${module}/sound/player.c ${module}/sound/position.c ${module}/sound/rate.c ${module}/sound/sound.c)
  foreach(file ${hot} ${ARGN})
    if(NOT IS_ABSOLUTE ${file})
      set(file ${CMAKE_CURRENT_SOURCE_DIR}/${file})
    endif()
    if(EXISTS ${file})
      zephyr_code_relocate(FILES ${file} LOCATION ITCM_TEXT NOKEEP)
    else()
      message(FATAL_ERROR "there is no ${file} to move")
    endif()
  endforeach()
endfunction()
