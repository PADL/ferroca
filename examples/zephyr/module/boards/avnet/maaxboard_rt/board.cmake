board_runner_args(pyocd "--target=mimxrt1170_cm7")
board_runner_args(jlink "--device=MIMXRT1176xxxA_M7" "--reset")
# LinkServer has no entry for this board, and the kit's would have the wrong flash: see README.md
board_runner_args(linkserver "--device=MIMXRT1176xxxxx:MIMXRT1170-EVK" "--core=cm7")

include(${ZEPHYR_BASE}/boards/common/linkserver.board.cmake)
include(${ZEPHYR_BASE}/boards/common/jlink.board.cmake)
include(${ZEPHYR_BASE}/boards/common/pyocd.board.cmake)
