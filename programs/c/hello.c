/* SPDX-License-Identifier: GPL-3.0-only */
/* A genuine C program for MALUS ring 3 — compiled by clang, linked by
 * tools/boot/link_elf.py.  No libc, no crt: _start is the ELF entry. */

#include "malus.h"

void _start(void) {
    malus_puts("HELLO FROM C\n");
    malus_exit(0);
}
