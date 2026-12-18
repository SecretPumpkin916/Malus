/* SPDX-License-Identifier: GPL-3.0-only */
/* Second real C program: reads the kernel's identity and TSC through the
 * syscall ABI and reports them.  Proves more than one program can be ported. */

#include "malus.h"

static void put_hex(u64 value) {
    static const char digits[] = "0123456789ABCDEF";
    char buf[18];
    buf[0] = '0'; buf[1] = 'x';
    for (int i = 0; i < 16; i++) {
        buf[2 + i] = digits[(value >> (60 - i * 4)) & 0xF];
    }
    buf[18 - 1] = '\n';
    malus_write(MALUS_STDOUT, buf, 18);
}

void _start(void) {
    malus_puts("SYSINFO FROM C\n");
    malus_puts("identity=");
    put_hex(malus_identity());
    malus_puts("uptime=");
    put_hex(malus_uptime());
    malus_exit(0);
}
