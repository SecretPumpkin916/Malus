/* SPDX-License-Identifier: GPL-3.0-only */
/* libc demo: exercises writable data (.data/.bss), a heap allocator, string
 * routines and a variadic formatter — all from a second translation unit.
 * The old single-object linker could not produce this image at all. */

#include "libc.h"

/* .bss: zero-initialized global, touched at runtime to prove writable data. */
static int run_count;

void _start(void) {
    /* .data: initialized globals with a cross-object pointer relocation. */
    malus_printf("libc demo: build=%d banner=%s\n", libc_build, libc_banner);

    /* cross-object calls: strlen/strcmp live in libc.o, not this TU. */
    malus_printf("strlen(banner)=%d cmp=%d\n",
                 (long)strlen(libc_banner),
                 (long)strcmp(libc_banner, "MALUS libc v0.1"));

    /* .bss: write a zero-initialized global from ring 3 and read it back. */
    run_count++;
    run_count++;
    malus_printf("runs=%d errno=%d\n", (long)run_count, (long)errno);

    /* heap: bump allocator over the .bss arena.  malloc(32) returns arena[0];
     * memset writes SSE-wide (clang lowers it to movdqu), so this also proves
     * user-mode SSE works after CR4.OSFXSR was enabled at boot. */
    void *p = malloc(32);
    if (p != NULL) {
        memset(p, 0xAB, 32);
        malus_printf("malloc heap=%d first=%x\n",
                     (long)heap_used(), (unsigned long)*(unsigned char *)p);
    } else {
        libc_puts("malloc FAILED");
    }

    /* formatter coverage: %u unsigned decimal, %c char, %d with LONG_MIN
     * (negative-magnitude conversion must not overflow signed long). */
    malus_printf("fmt u=%u c=%c neg=%d\n",
                 (unsigned long)4294967295UL, (int)'Z', (long)-9223372036854775807L - 1L);

    /* memcpy/memcmp live in libc.o; copy a string into .bss-backed heap and
     * compare it back. Both were declared in libc.h but never exercised. */
    char *dst = (char *)malloc(16);
    if (dst != NULL) {
        memcpy(dst, "COPY", 5);
        malus_printf("memcpy=%s memcmp=%d\n", dst, (long)memcmp(dst, "COPY", 5));
    }

    malus_exit(0);
}
