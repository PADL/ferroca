cmake_minimum_required(VERSION 3.20.0)
find_package(Zephyr REQUIRED HINTS $ENV{ZEPHYR_BASE})
project(ferroca_actuators C)

if(CONFIG_CPU_CORTEX_M3)
  set(RUST_TARGET thumbv7m-none-eabi)
elseif((CONFIG_CPU_CORTEX_M4 OR CONFIG_CPU_CORTEX_M7) AND CONFIG_FP_HARDABI)
  set(RUST_TARGET thumbv7em-none-eabihf)
elseif(CONFIG_CPU_CORTEX_M4 OR CONFIG_CPU_CORTEX_M7)
  set(RUST_TARGET thumbv7em-none-eabi)
else()
  message(FATAL_ERROR "no Rust target known for this board")
endif()

set(RUST_DIR ${CMAKE_CURRENT_BINARY_DIR}/rust)
set(RUST_LIBRARY ${RUST_DIR}/${RUST_TARGET}/release/libferroca_zephyr.a)
add_custom_target(rust_build
  COMMAND cargo build --release --target ${RUST_TARGET} --target-dir ${RUST_DIR}
  WORKING_DIRECTORY ${CMAKE_CURRENT_SOURCE_DIR}/rust
  BYPRODUCTS ${RUST_LIBRARY}
  USES_TERMINAL
)
add_library(ferroca_zephyr STATIC IMPORTED GLOBAL)
set_target_properties(ferroca_zephyr PROPERTIES IMPORTED_LOCATION ${RUST_LIBRARY})
add_dependencies(ferroca_zephyr rust_build)

target_sources(app PRIVATE src/main.c)
target_link_libraries(app PRIVATE ferroca_zephyr)
