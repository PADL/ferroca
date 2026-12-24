include(${ZEPHYR_BASE}/boards/nxp/common/mpu/mpu.cmake)

if(CONFIG_NXP_IMXRT_BOOT_HEADER)
  zephyr_library()
  zephyr_library_sources(dcd.c)
  if(CONFIG_BOOT_FLEXSPI_NOR)
    zephyr_library_sources(flash.c)
    # for what the block of settings looks like, not for the kit's own settings
    zephyr_library_include_directories(${ZEPHYR_BASE}/boards/nxp/mimxrt1170_evk/xip)
  endif()
endif()
