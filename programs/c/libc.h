/* SPDX-License-Identifier: GPL-3.0-only */
/* Minimal freestanding libc for MALUS ring 3.
 *
 * This is a REAL library, not macros over malus.h: it owns writable data
 * (.data / .bss), a bump allocator, string routines and a variadic formatter.
 * It is deliberately small — no FILE, no locale, no floating point, no
 * pthread.  Link libc.o together with the program into one ET_EXEC.
 */
#ifndef MALUS_LIBC_H
#define MALUS_LIBC_H

#include "malus.h"

typedef unsigned long size_t;
typedef unsigned long uintptr_t;

#define NULL ((void *)0)

/* errno lives in .bss.  A libc without a writable data segment is a pile of
 * macros pretending to be a library; this global is the proof it is real. */
extern int errno;

/* Initialized globals: .data, including a pointer needing a R_X86_64_64
 * relocation against .rodata.  These are what the old linker rejected. */
extern int libc_build;
extern const char *libc_banner;

/* string.h subset */
void  *memset(void *dst, int c, size_t n);
void  *memcpy(void *dst, const void *src, size_t n);
int    memcmp(const void *a, const void *b, size_t n);
size_t strlen(const char *s);
int    strcmp(const char *a, const char *b);

/* stdlib.h subset — bump allocator over a static arena in .bss */
void  *malloc(size_t n);
void   free(void *p);
size_t heap_used(void);

/* stdio.h subset — write-only, formatted into a stack buffer */
int malus_printf(const char *fmt, ...);
int libc_puts(const char *s);

#endif /* MALUS_LIBC_H */
