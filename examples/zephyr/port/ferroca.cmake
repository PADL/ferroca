# Builds the Rust library in ${CMAKE_CURRENT_SOURCE_DIR}/rust, whose crate is called `crate`,
# and links it, port.c and controls.c into the application.
function(ferroca_application crate)
  if(CONFIG_CPU_CORTEX_M3)
    set(target thumbv7m-none-eabi)
  elseif((CONFIG_CPU_CORTEX_M4 OR CONFIG_CPU_CORTEX_M7) AND CONFIG_FP_HARDABI)
    set(target thumbv7em-none-eabihf)
  elseif(CONFIG_CPU_CORTEX_M4 OR CONFIG_CPU_CORTEX_M7)
    set(target thumbv7em-none-eabi)
  elseif(CONFIG_ARCH_POSIX AND CONFIG_64BIT)
    set(target ${CMAKE_HOST_SYSTEM_PROCESSOR}-unknown-linux-gnu)
  else()
    message(FATAL_ERROR "no Rust target known for this board")
  endif()

  set(directory ${CMAKE_CURRENT_BINARY_DIR}/rust)
  set(library ${directory}/${target}/release/lib${crate}.a)
  add_custom_target(rust_build
    COMMAND cargo build --release --target ${target} --target-dir ${directory}
    WORKING_DIRECTORY ${CMAKE_CURRENT_SOURCE_DIR}/rust
    BYPRODUCTS ${library}
    USES_TERMINAL
  )
  add_library(rust_library STATIC IMPORTED GLOBAL)
  set_target_properties(rust_library PROPERTIES IMPORTED_LOCATION ${library})
  add_dependencies(rust_library rust_build)

  target_sources(app PRIVATE
    ${CMAKE_CURRENT_FUNCTION_LIST_DIR}/controls.c
    ${CMAKE_CURRENT_FUNCTION_LIST_DIR}/port.c)
  target_link_libraries(app PRIVATE rust_library)
endfunction()
