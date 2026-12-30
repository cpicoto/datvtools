MEMORY { code (rx) : ORIGIN = 0x00000000, LENGTH = 4M
         ram (rwx) : ORIGIN = 0x20000000, LENGTH = 4M }
SECTIONS {
  .text : { KEEP(*(.vectors)) *(.text*) *(.rodata*) *(.init_array*) } > code
  .ARM.exidx : { __exidx_start = .; *(.ARM.exidx*) __exidx_end = .; } > code
  .data : { _sdata = .; *(.data*) _edata = .; } > ram AT> code
  _ldata = LOADADDR(.data);
  .bss : { _sbss = .; *(.bss*) *(COMMON) . = ALIGN(8); _ebss = .; end = .; } > ram
  _stack = 0x20000000 + 4M;
}
