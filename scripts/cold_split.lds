SECTIONS {
  .rodata.pager : ALIGN(4096) {
    *libcroft_cold_pager.a:*(.rodata .rodata.*)
  }
} INSERT BEFORE .rodata;

SECTIONS {
  .rodata.ts_pack : ALIGN(4096) {
    *(.rodata.ts_pack .rodata.ts_pack.*)
  }
} INSERT AFTER .rodata;

SECTIONS {
  .text.pager : ALIGN(4096) {
    *libcroft_cold_pager.a:*(.text .text.*)
  }
} INSERT BEFORE .text;
