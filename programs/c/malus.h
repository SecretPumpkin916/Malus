/* SPDX-License-Identifier: GPL-3.0-only */
/* MALUS ring-3 syscall ABI — the C side of src/syscalls.rs.
 *
 * The kernel ABI (x86_64, `syscall` instruction):
 *   RAX = opcode, RDI/RSI/RDX/R10/R8 = args 1..5, RAX = return.
 * Unknown opcodes return u64::MAX (DENIED), never a plausible success.
 *
 * This header is freestanding: no libc, no std, no startup.  Compile with
 *   clang -target x86_64-unknown-none -ffreestanding -fno-pic -mno-red-zone
 */
#ifndef MALUS_H
#define MALUS_H

typedef unsigned long u64;
typedef unsigned int  u32;
typedef int           i32;

/* Opcode numbers — must match src/syscalls.rs exactly. */
#define MALUS_EXIT      0ULL
#define MALUS_WRITE     1ULL
#define MALUS_IDENTITY  2ULL
#define MALUS_OPEN      3ULL
#define MALUS_READ      4ULL
#define MALUS_CLOSE     5ULL
#define MALUS_GETC      6ULL
#define MALUS_READDIR   7ULL
#define MALUS_UPTIME    8ULL
#define MALUS_FORK      9ULL
#define MALUS_EXEC      10ULL
#define MALUS_WAIT      11ULL
#define MALUS_YIELD     12ULL
#define MALUS_NICE      13ULL
#define MALUS_LOCK      14ULL
#define MALUS_UNLOCK    15ULL

#define MALUS_STDOUT    1ULL
#define MALUS_DENIED    (~0ULL)

/* Raw syscall with up to three register args.  `rcx` and `r11` are clobbered
 * by the syscall instruction itself and must be in the clobber list. */
static inline u64 malus_syscall3(u64 op, u64 a1, u64 a2, u64 a3) {
    u64 ret;
    __asm__ volatile (
        "syscall"
        : "=a" (ret)
        : "a" (op), "D" (a1), "S" (a2), "d" (a3)
        : "rcx", "r11", "memory"
    );
    return ret;
}

static inline u64 malus_syscall1(u64 op, u64 a1) {
    return malus_syscall3(op, a1, 0, 0);
}

static inline void malus_write(u64 fd, const char *buf, u64 len) {
    malus_syscall3(MALUS_WRITE, fd, (u64)buf, len);
}

static inline void malus_puts(const char *s) {
    u64 n = 0;
    while (s[n] != '\0') n++;
    malus_write(MALUS_STDOUT, s, n);
}

static inline u64 malus_uptime(void) {
    return malus_syscall1(MALUS_UPTIME, 0);
}

static inline u64 malus_identity(void) {
    return malus_syscall1(MALUS_IDENTITY, 0);
}

/* DENIED is the one return value no valid handle or byte count can equal. */
static inline int malus_ok(u64 ret) {
    return ret != MALUS_DENIED;
}

/* Every freestanding program must define _start and never return from it.
 * Exit through the kernel opcode; the handler retires the ring-3 process. */
static inline void malus_exit(u64 code) {
    __asm__ volatile (
        "syscall"
        :
        : "a" (MALUS_EXIT), "D" (code)
        : "rcx", "r11", "memory"
    );
    __builtin_unreachable();
}

#endif /* MALUS_H */
