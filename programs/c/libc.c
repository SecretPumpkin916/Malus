// SPDX-License-Identifier: GPL-3.0-only
/* Minimal freestanding libc implementation for MALUS ring 3.
 *
 * The point of this file is not completeness: it is to put REAL initialized
 * data (.data), zero-initialized data (.bss) and cross-object symbols through
 * the C toolchain.  hello.c could live entirely in one .o; libc.c cannot.
 */

#include "libc.h"

/* ---- writable data: .data (file-backed) and .bss (zero-filled) ---------- */

int errno = 0;                 /* .bss: zero-initialized global       */
int libc_build = 24;           /* .data: non-zero initializer         */
const char *libc_banner = "MALUS libc v0.1";  /* .data pointer -> .rodata */

#define ARENA_SIZE 4096
static unsigned char arena[ARENA_SIZE];  /* .bss: malloc backing store */
static size_t arena_used = 0;

/* ---- string.h ---------------------------------------------------------- */

void *memset(void *dst, int c, size_t n) {
    unsigned char *p = (unsigned char *)dst;
    for (size_t i = 0; i < n; i++) p[i] = (unsigned char)c;
    return dst;
}

void *memcpy(void *dst, const void *src, size_t n) {
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    for (size_t i = 0; i < n; i++) d[i] = s[i];
    return dst;
}

int memcmp(const void *a, const void *b, size_t n) {
    const unsigned char *x = (const unsigned char *)a;
    const unsigned char *y = (const unsigned char *)b;
    for (size_t i = 0; i < n; i++) {
        if (x[i] < y[i]) return -1;
        if (x[i] > y[i]) return 1;
    }
    return 0;
}

size_t strlen(const char *s) {
    size_t n = 0;
    while (s[n] != '\0') n++;
    return n;
}

int strcmp(const char *a, const char *b) {
    while (*a && *a == *b) { a++; b++; }
    return (int)(unsigned char)*a - (int)(unsigned char)*b;
}

/* ---- stdlib.h: bump allocator ------------------------------------------ */

/* Round up to an 8-byte boundary so every returned pointer is aligned.
 * No free-list yet: free() is a no-op, which is honest for a bump allocator. */
void *malloc(size_t n) {
    size_t aligned = (n + 7) & ~((size_t)7);
    if (aligned == 0) aligned = 8;
    if (aligned > ARENA_SIZE - arena_used) {
        errno = 1;             /* ENOMEM, MALUS-specific value */
        return NULL;
    }
    void *p = &arena[arena_used];
    arena_used += aligned;
    return p;
}

void free(void *p) { (void)p; }

size_t heap_used(void) { return arena_used; }

/* ---- stdio.h: minimal formatted output --------------------------------- */

/* malus_printf formats into a local stack buffer, so it is reentrant.
 * The decimal conversion is done in place (no tmp[]).  This used to need a
 * static .bss buffer because clang's va_list save area uses aligned SSE
 * stores that faulted without CR4.OSFXSR; that root cause is now fixed at
 * boot, so a normal stack frame works. */
int malus_printf(const char *fmt, ...) {
    char out[256];
    int at = 0;
    __builtin_va_list ap;
    __builtin_va_start(ap, fmt);
    for (const char *p = fmt; *p != '\0' && at < 250; p++) {
        if (*p != '%') { out[at++] = *p; continue; }
        p++;
        if (*p == '\0') break;
        if (*p == 's') {
            const char *v = __builtin_va_arg(ap, const char *);
            if (v == NULL) v = "(null)";
            while (*v != '\0' && at < 250) out[at++] = *v++;
        } else if (*p == 'd' || *p == 'u') {
            /* %d and %u share unsigned-magnitude conversion so LONG_MIN
             * negates correctly: -LONG_MIN overflows signed long, but
             * (unsigned long)0 - (unsigned long)v does not. */
            char kind = *p;
            unsigned long v;
            if (kind == 'd') {
                long sv = __builtin_va_arg(ap, long);
                if (sv < 0) {
                    out[at++] = '-';
                    v = (unsigned long)0 - (unsigned long)sv;
                } else {
                    v = (unsigned long)sv;
                }
            } else {
                v = __builtin_va_arg(ap, unsigned long);
            }
            int start = at;
            do { out[at++] = (char)('0' + (v % 10)); v /= 10; } while (v && at < 250);
            for (int i = start, j = at - 1; i < j; i++, j--) {
                char c = out[i]; out[i] = out[j]; out[j] = c;
            }
        } else if (*p == 'c') {
            int v = __builtin_va_arg(ap, int);   /* char promotes to int */
            out[at++] = (char)v;
        } else if (*p == 'x') {
            unsigned long v = __builtin_va_arg(ap, unsigned long);
            out[at++]='0'; out[at++]='x';
            int started = 0;
            for (int sh = 60; sh >= 0; sh -= 4) {
                unsigned int nib = (unsigned int)((v >> sh) & 0xF);
                if (nib || started) { started = 1; out[at++] = "0123456789abcdef"[nib]; }
            }
            if (!started) out[at++] = '0';
        } else if (*p == '%') {
            out[at++] = '%';
        } else {
            out[at++] = '%'; out[at++] = *p;
        }
    }
    __builtin_va_end(ap);
    if (at > 0) malus_write(MALUS_STDOUT, out, (u64)at);
    return at;
}

int libc_puts(const char *s) {
    size_t n = strlen(s);
    if (n == 0) return 0;
    malus_write(MALUS_STDOUT, s, (u64)n);
    return (int)n;
}
