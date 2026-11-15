# The two relocations of Espressif's GNU-assembled Wi-Fi blobs that broke an lld link, as
# GNU as emits them; build.rs links the object and checks the result (`linker_check`).
# - `table` is a jump-table word: R_XTENSA_32 against `.text.case + 0`, the offset to
#   `.Lcase` stored in the word itself. esp-clang's ld.lld 22 writes S+A and drops it: the
#   word becomes the section base, as ppTask's jump table did (`Illegal` when Wi-Fi starts).
# - `call8 f` under --longcalls carries R_XTENSA_ASM_EXPAND, which rustc's rust-lld 23
#   without the fork's fix aborts on.
# Regenerate: xtensa-esp32s3-elf-as --longcalls -o gnu-relocs.o gnu-relocs.s (GCC 15.2).
    .section .text.case, "ax"
    .global _start
    .align 4
_start:
    entry a1, 32
    call8 f
    retw
    .space 12
.Lcase:
    retw
    .section .text.f, "ax"
    .global f
    .align 4
f:
    entry a1, 32
    retw
    .section .rodata.table, "a"
    .global table
    .align 4
table:
    .word .Lcase
