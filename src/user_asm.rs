// SPDX-License-Identifier: GPL-3.0-only
//! # User-mode assembly surface
//!
//! The two instructions that cross the privilege boundary, written once in
//! assembly: `user_jump` enters ring 3 through `iretq` (which, unlike a
//! same-privilege return, *does* switch to the ring-3 stack from the frame),
//! and `syscall_entry` is the kernel half of the `syscall` instruction.

core::arch::global_asm!(
    r#"
    .section .text, "ax"
    .align 16

    /* ---- enter ring 3 ----
     * rdi = address of a UserFrame (RIP, CS, RFLAGS, RSP, SS).
     * iretq with CS RPL=3 crosses privilege: CPU pops RIP/CS/RFLAGS/RSP/SS
     * and switches to the user stack.  No return: the user program owns the
     * CPU until it issues syscall or faults. */
    .global user_jump
user_jump:
    movq %rdi, %rsp
    xorq %rbp, %rbp
    iretq

    /* ---- syscall entry from ring 3 ----
     * `syscall` saved the return RIP in RCX and RFLAGS in R11, and loaded
     * CS/SS from the STAR MSR.  We switch to a per-CPU kernel stack, save the
     * user image, then call Rust.  On return sysretq goes back to ring 3. */
    .global syscall_entry
syscall_entry:
    swapgs                         /* kernel GS base holds our TCB */
    movq %rsp, %gs:0               /* stash user rsp in TCB slot 0 */
    movq %gs:8, %rsp               /* load kernel stack top */

    /* SysV-ish frame.  Offsets from frame base:
     *   0:rax  1:rdi  2:rsi  3:rdx  4:rcx(user rip)
     *   5:r11(user rflags)  6:rbx  7:rbp  8:r12..15 */
    pushq %r15
    pushq %r14
    pushq %r13
    pushq %r12
    pushq %rbp
    pushq %rbx
    pushq %r11                     /* user rflags */
    pushq %rcx                     /* user rip */
    pushq %rdx
    pushq %rsi
    pushq %rdi
    pushq %rax                     /* opcode */

    movq %rsp, %rdi                /* frame base for Rust */
    call syscall_dispatch
    movq %rax, (%rsp)              /* return value -> user rax slot */

    popq %rax
    popq %rdi
    popq %rsi
    popq %rdx
    popq %rcx                      /* user rip -> RCX for sysretq */
    popq %r11                      /* user rflags -> R11 */
    popq %rbx
    popq %rbp
    popq %r12
    popq %r13
    popq %r14
    popq %r15
    movq %gs:0, %rsp               /* restore user rsp */
    swapgs
    sysretq

    /* ---- the user program's machine code ----
     * Copied into the user code page at setup.  It lives in kernel .text here
     * only as a byte template; it executes from the low user mapping.  The
     * program proves ring-3 execution by issuing syscalls with a marker in
     * RDI and re-entering with a fresh marker each time.  RAX = opcode 2 is
     * the Gate Identity operation (returns the version code). */
    .align 16
    .global user_program
    .type user_program, @function
user_program:
    movq $0x1111, %rdi
    movq $2, %rax                  /* Identity */
    syscall
    movq $0x2222, %rdi
    movq $2, %rax
    syscall
    movq $0x3333, %rdi
    movq $2, %rax
    syscall
    movq $0, %rax                  /* opcode 0: exit -> kernel halts */
    syscall
1:  hlt                            /* unreachable: exit halts in kernel */
    jmp 1b
    .size user_program, .-user_program

    /* ---- user program length marker ---- */
    .global user_program_end
user_program_end:

    /* ---- libc-equivalent user program: open/read/write/exit ----
     * This is what a C runtime would emit for fopen/fread/write.  Every
     * call is a plain syscall with the shared ABI; the kernel supplies the
     * authority, never the program.  RIP-relative addressing keeps all data
     * inside the user page after the ELF loader copies it there. */
    .align 16
    .global user_syscall_program
    .type user_syscall_program, @function
user_syscall_program:
    leaq user_path(%rip), %rdi
    xorl %esi, %esi
    movl $3, %eax                  /* OP_OPEN */
    syscall
    movq %rax, %r12
    movq %r12, %rdi
    leaq user_buf(%rip), %rsi
    movl $32, %edx
    movl $4, %eax                  /* OP_READ */
    syscall
    movq %rax, %r13
    movl $1, %edi                  /* stdout */
    leaq user_buf(%rip), %rsi
    movq %r13, %rdx
    movl $1, %eax                  /* OP_WRITE */
    syscall
    xorl %eax, %eax                /* OP_EXIT */
    syscall
1:  hlt
    jmp 1b
user_path:
    .asciz "/config"
user_buf:
    .skip 32
    .size user_syscall_program, .-user_syscall_program
    .global user_syscall_program_end
user_syscall_program_end:

    /* ---- second process: distinct syscall markers ---- */
    .align 16
    .global user_program_b
    .type user_program_b, @function
user_program_b:
    movq $0xAAAA, %rdi
    movq $2, %rax
    syscall
    movq $0xBBBB, %rdi
    movq $2, %rax
    syscall
    movq $0, %rax                  /* exit */
    syscall
1:  hlt
    jmp 1b
    .size user_program_b, .-user_program_b
    .global user_program_b_end
user_program_b_end:

    /* ---- user demand paging: fault in two low-half data pages ----
     * 0x4000_5000 and 0x4000_6000 are NOT installed by install_user_page()
     * (which only covers pages 0..4).  Reading page 5 raises #PF(U=1,W=0):
     * pf_dispatch maps it read-only and iretq retries.  Writing page 6 raises
     * #PF(U=1,W=1): mapped writable, then the magic is stored and read back.
     * The observed values are reported through OP_IDENTITY's rdi argument. */
    .align 16
    .global user_demand_program
    .type user_demand_program, @function
user_demand_program:
    /* Deliberately fault after a syscall: SYSRETQ restores CS/SS from STAR
     * (+16/+8 in 64-bit mode), a different path from IRETQ's frame.  Keeping
     * one fault on each side of the syscall catches a swapped GDT layout. */
    movq 0x40005000, %r9           /* fault #1: read unmapped page 5 -> 0 */
    addq $1, %r9                   /* expect 0 -> report 1 */

    movq %r9, %rdi                 /* report fault #1 result = 1 */
    movq $2, %rax                  /* OP_IDENTITY: kernel prints rdi */
    syscall

    movabsq $0xCAFEBABE, %r8
    movq %r8, 0x40006000           /* fault #2 AFTER syscall: write page 6 */
    movq 0x40006000, %r12          /* read back the same page, no fault */

    movq %r12, %rdi
    movq $2, %rax
    syscall

    xorl %eax, %eax                /* OP_EXIT */
    syscall
1:  hlt
    jmp 1b
    .size user_demand_program, .-user_demand_program
    .global user_demand_program_end
user_demand_program_end:

    /* ---- copy-on-write: two VAs share one read-only frame ----
     * The kernel maps page 7 (0x40007000) and page 8 (0x40008000) to the same
     * physical frame, present + user + COW bit, no WRITABLE.  Reads see the
     * shared magic.  A store to page 7 raises #PF(P=1,W=1,U=1); pf.rs copies
     * the frame and makes only page 7 writable.  Page 8 must still see the
     * original magic -- that divergence is the proof of real COW. */
    .align 16
    .global user_cow_program
    .type user_cow_program, @function
user_cow_program:
    movq 0x40007000, %r9           /* shared magic via VA A (no fault) */
    movq 0x40008000, %r10          /* same magic via alias VA B (no fault) */

    /* Fault after a read but before any syscall: exercise COW repair on the
     * iretq path, then sysretq on the two reports below. */
    movabsq $0xDEADBEEFCAFE1234, %r8
    movq %r8, 0x40007000           /* COW fault -> copy -> retry store */

    movq 0x40007000, %r11          /* VA A now sees the new value */
    movq 0x40008000, %r12          /* VA B must still see the old magic */

    movq %r11, %rdi                /* report new value (VA A) */
    movq $2, %rax
    syscall
    movq %r12, %rdi                /* report old value (VA B) */
    movq $2, %rax
    syscall

    xorl %eax, %eax                /* OP_EXIT */
    syscall
1:  hlt
    jmp 1b
    .size user_cow_program, .-user_cow_program
    .global user_cow_program_end
user_cow_program_end:

    /* ---- fork + copy-on-write across two address spaces ----
     * space0 runs user_fork_parent: it reads the shared magic, writes a new
     * value (raising #PF which splits space0's COW page into a private frame),
     * then calls OP_FORK.  The kernel forks space0 into space1, switches CR3,
     * and resets RIP to USER_VBASE.  user_fork_child (loaded into space1's
     * code frame) then reads the same VA -- it must still see the ORIGINAL
     * magic, proving the child kept the untouched shared frame. */
    .align 16
    .global user_fork_parent
    .type user_fork_parent, @function
user_fork_parent:
    movq 0x40007000, %r9           /* shared magic via COW VA */
    movq %r9, %rdi                 /* report original magic */
    movq $2, %rax
    syscall
    movq $9, %rax                  /* OP_FORK: clone space0 into space1 */
    syscall                        /* returns child pid in rax; no CR3 switch */
    movabsq $0xFEEDFACEDEADBEEF, %r8
    movq %r8, 0x40007000           /* COW fault -> parent gets private frame */
    movq 0x40007000, %r10          /* parent now sees the new value */
    movq %r10, %rdi                /* report parent's post-write value */
    movq $2, %rax
    syscall
    movq $10, %rax                 /* OP_EXEC -> kernel swaps CR3 into child */
    syscall
    movq $0, %rax                  /* unreachable fallback */
    syscall
1:  hlt
    jmp 1b
    .size user_fork_parent, .-user_fork_parent
    .global user_fork_parent_end
user_fork_parent_end:

    .align 16
    .global user_fork_child
    .type user_fork_child, @function
user_fork_child:
    movq 0x40007000, %r11          /* must be ORIGINAL magic, not parent's write */
    movq %r11, %rdi                /* report child's view */
    movq $2, %rax
    syscall
    movq $0, %rax                  /* OP_EXIT */
    syscall
1:  hlt
    jmp 1b
    .size user_fork_child, .-user_fork_child
    .global user_fork_child_end
user_fork_child_end:

    /* ---- deliberate violation: read kernel memory from ring 3 ----
     * The kernel's huge page is supervisor-only; this must raise #PF that
     * reaches the kernel fault handler instead of double-faulting. */
    .align 16
    .global user_violation
    .type user_violation, @function
user_violation:
    movq 0x200000, %rax        /* kernel .text address, U/S=0 */
1:  jmp 1b
    .size user_violation, .-user_violation
    .global user_violation_end
user_violation_end:

    /* ---- interactive shell: the "complete system" user program ----
     * Reads COM1 one byte at a time through OP_GETC (non-blocking poll),
     * edits a line, and dispatches commands through the same syscall ABI.
     * All strings and buffers live in the user page; no kernel pointer is
     * ever dereferenced directly. */
    .align 16
    .global user_shell
    .type user_shell, @function
user_shell:
    leaq sh_banner(%rip), %rsi
    movl $sh_banner_len, %edx
    call sh_puts

sh_prompt:
    leaq sh_ps1(%rip), %rsi
    movl $sh_ps1_len, %edx
    call sh_puts
    xorl %r12d, %r12d             /* line length */

sh_read:
    movl $6, %eax                 /* OP_GETC */
    syscall
    testb %al, %al
    jz sh_read                    /* no byte: poll again */
    cmpb $0x0D, %al
    je sh_execute
    cmpb $0x0A, %al
    je sh_execute
    cmpb $0x08, %al
    je sh_backspace
    cmpb $0x7F, %al
    je sh_backspace
    cmpl $254, %r12d
    jge sh_prompt
    leaq sh_line(%rip), %r13
    movb %al, (%r13,%r12)
    movb %al, sh_echo(%rip)
    leaq sh_echo(%rip), %rsi
    movl $1, %edx
    call sh_puts
    incl %r12d
    jmp sh_read

sh_backspace:
    testl %r12d, %r12d
    jz sh_read
    decl %r12d
    leaq sh_bs(%rip), %rsi
    movl $sh_bs_len, %edx
    call sh_puts
    jmp sh_read

sh_execute:
    leaq sh_line(%rip), %r13
    movb $0, (%r13,%r12)
    xorl %r14d, %r14d             /* scan for first space */
sh_find_space:
    cmpl %r12d, %r14d
    jge sh_no_space
    cmpb $' ', (%r13,%r14)
    je sh_got_space
    incl %r14d
    jmp sh_find_space
sh_got_space:
    movb $0, (%r13,%r14)
    leaq 1(%r13,%r14), %r15       /* r15 = argument string */
    jmp sh_dispatch
sh_no_space:
    leaq (%r13,%r12), %r15
sh_dispatch:
    movq %r13, %rdi
    leaq sh_cmd_help(%rip), %rsi
    call sh_streq
    testl %eax, %eax
    jnz sh_do_help
    movq %r13, %rdi
    leaq sh_cmd_echo(%rip), %rsi
    call sh_streq
    testl %eax, %eax
    jnz sh_do_echo
    movq %r13, %rdi
    leaq sh_cmd_cat(%rip), %rsi
    call sh_streq
    testl %eax, %eax
    jnz sh_do_cat
    movq %r13, %rdi
    leaq sh_cmd_ls(%rip), %rsi
    call sh_streq
    testl %eax, %eax
    jnz sh_do_ls
    movq %r13, %rdi
    leaq sh_cmd_cd(%rip), %rsi
    call sh_streq
    testl %eax, %eax
    jnz sh_do_cd
    movq %r13, %rdi
    leaq sh_cmd_pwd(%rip), %rsi
    call sh_streq
    testl %eax, %eax
    jnz sh_do_pwd
    movq %r13, %rdi
    leaq sh_cmd_ver(%rip), %rsi
    call sh_streq
    testl %eax, %eax
    jnz sh_do_ver
    movq %r13, %rdi
    leaq sh_cmd_up(%rip), %rsi
    call sh_streq
    testl %eax, %eax
    jnz sh_do_up
    movq %r13, %rdi
    leaq sh_cmd_ps(%rip), %rsi
    call sh_streq
    testl %eax, %eax
    jnz sh_do_ps
    movq %r13, %rdi
    leaq sh_cmd_fork(%rip), %rsi
    call sh_streq
    testl %eax, %eax
    jnz sh_do_fork
    movq %r13, %rdi
    leaq sh_cmd_clear(%rip), %rsi
    call sh_streq
    testl %eax, %eax
    jnz sh_do_clear
    movq %r13, %rdi
    leaq sh_cmd_exit(%rip), %rsi
    call sh_streq
    testl %eax, %eax
    jnz sh_do_exit
    leaq sh_unknown(%rip), %rsi
    movl $sh_unknown_len, %edx
    call sh_puts
    jmp sh_prompt

sh_do_help:
    leaq sh_help(%rip), %rsi
    movl $sh_help_len, %edx
    call sh_puts
    jmp sh_prompt

sh_do_echo:
    movq %r15, %rdi
    call sh_strlen
    movq %rax, %rdx
    movq %r15, %rsi
    call sh_puts
    leaq sh_nl(%rip), %rsi
    movl $1, %edx
    call sh_puts
    jmp sh_prompt

sh_do_cat:
    movq %r15, %rdi               /* path */
    movl $3, %eax                 /* OP_OPEN */
    syscall
    cmpq $-1, %rax
    je sh_cat_bad
    movq %rax, %r12               /* fd */
    movq %r12, %rdi
    leaq sh_scratch(%rip), %rsi
    movl $511, %edx
    movl $4, %eax                 /* OP_READ */
    syscall
    cmpq $-1, %rax
    je sh_cat_bad
    movq %rax, %rdx
    leaq sh_scratch(%rip), %rsi
    call sh_puts
    leaq sh_nl(%rip), %rsi
    movl $1, %edx
    call sh_puts
    movq %r12, %rdi
    movl $5, %eax                 /* OP_CLOSE */
    syscall
    jmp sh_prompt
sh_cat_bad:
    leaq sh_nofile(%rip), %rsi
    movl $sh_nofile_len, %edx
    call sh_puts
    jmp sh_prompt

sh_do_ls:
    /* r15 = argument; empty resolves to cwd, absolute/relative both work. */
    movq %r15, %rdi
    leaq sh_scratch(%rip), %rsi
    movl $511, %edx
    movl $7, %eax                 /* OP_READDIR */
    syscall
    cmpq $-1, %rax
    je sh_ls_bad
    movq %rax, %rdx
    leaq sh_scratch(%rip), %rsi
    call sh_puts
    jmp sh_prompt
sh_ls_bad:
    leaq sh_badcd(%rip), %rsi
    movl $sh_badcd_len, %edx
    call sh_puts
    jmp sh_prompt

sh_do_cd:
    /* r15 = argument (may be empty).  Empty means home = "/". */
    movq %r15, %rdi
    call sh_strlen
    testq %rax, %rax
    jnz sh_cd_call
    leaq sh_root(%rip), %r15
sh_cd_call:
    movq %r15, %rdi               /* path in RDI */
    movl $16, %eax                /* OP_CHDIR */
    syscall
    testq %rax, %rax              /* 0 = success, DENIED = u64::MAX */
    jnz sh_cd_bad
    jmp sh_prompt
sh_cd_bad:
    leaq sh_badcd(%rip), %rsi
    movl $sh_badcd_len, %edx
    call sh_puts
    jmp sh_prompt

sh_do_pwd:
    leaq sh_scratch(%rip), %rdi   /* buffer in RDI */
    movl $511, %esi               /* capacity in RSI */
    movl $17, %eax                /* OP_GETCWD */
    syscall
    cmpq $-1, %rax                /* DENIED? */
    je sh_prompt
    movq %rax, %rdx               /* length returned in RAX */
    leaq sh_scratch(%rip), %rsi
    call sh_puts
    leaq sh_nl(%rip), %rsi
    movl $1, %edx
    call sh_puts
    jmp sh_prompt

sh_do_ver:
    movl $2, %eax                 /* OP_IDENTITY */
    syscall
    call sh_putnum
    jmp sh_prompt

sh_do_up:
    movl $8, %eax                 /* OP_UPTIME */
    syscall
    call sh_putnum
    jmp sh_prompt

sh_do_ps:
    movl $12, %eax                 /* OP_YIELD: refresh state */
    syscall
    leaq sh_ps_out(%rip), %rsi
    movl $sh_ps_out_len, %edx
    call sh_puts
    jmp sh_prompt

sh_do_fork:
    movl $9, %eax                  /* OP_FORK */
    syscall
    movq %rax, %r12
    call sh_putnum
    jmp sh_prompt

sh_do_clear:
    xorl %r14d, %r14d
sh_clear_loop:
    leaq sh_nl(%rip), %rsi
    movl $1, %edx
    call sh_puts
    incl %r14d
    cmpl $24, %r14d
    jl sh_clear_loop
    jmp sh_prompt

sh_do_exit:
    xorl %eax, %eax               /* OP_EXIT */
    syscall
1:  hlt
    jmp 1b

/* rsi = string, rdx = length; fd 1 is stdout. */
sh_puts:
    movl $1, %edi
    movl $1, %eax
    syscall
    ret

/* rdi = string -> rax = length. */
sh_strlen:
    pushq %rdi
    xorl %eax, %eax
1:  cmpb $0, (%rdi,%rax)
    je 2f
    incq %rax
    jmp 1b
2:  popq %rdi
    ret

/* rdi = a, rsi = b -> rax = 1 if equal. */
sh_streq:
    pushq %rdi
    pushq %rsi
1:  movb (%rdi), %al
    cmpb %al, (%rsi)
    jne 2f
    testb %al, %al
    jz 3f
    incq %rdi
    incq %rsi
    jmp 1b
2:  xorl %eax, %eax
    jmp 4f
3:  movl $1, %eax
4:  popq %rsi
    popq %rdi
    ret

/* rax = number; prints decimal + newline. */
sh_putnum:
    leaq sh_num(%rip), %rdi
    addq $20, %rdi
    movl $10, %r10d
    xorl %r11d, %r11d
1:  xorl %edx, %edx
    divq %r10
    addb $'0', %dl
    decq %rdi
    movb %dl, (%rdi)
    incq %r11
    testq %rax, %rax
    jnz 1b
    movq %rdi, %rsi
    movq %r11, %rdx
    call sh_puts
    leaq sh_nl(%rip), %rsi
    movl $1, %edx
    call sh_puts
    ret

    /* data lives inside the copied image: the end marker must come after
     * every string and buffer, otherwise RIP-relative string fetches land
     * on uninitialised user memory. */
    .align 16
sh_line:    .skip 256
sh_scratch: .skip 512
sh_num:     .skip 20
sh_echo:    .byte 0
sh_nl:      .byte 0x0A
sh_bs:      .ascii "\b \b"
    .equ sh_bs_len, 3
sh_root:    .asciz "/"
sh_cmd_help:  .asciz "help"
sh_cmd_echo:  .asciz "echo"
sh_cmd_cat:   .asciz "cat"
sh_cmd_ls:    .asciz "ls"
sh_cmd_cd:    .asciz "cd"
sh_cmd_pwd:   .asciz "pwd"
sh_cmd_ver:   .asciz "version"
sh_cmd_up:    .asciz "uptime"
sh_cmd_clear: .asciz "clear"
sh_cmd_exit:  .asciz "exit"
sh_cmd_ps:    .asciz "ps"
sh_cmd_fork:  .asciz "fork"
sh_banner: .ascii "\nMalus shell 0.1 — type help\n"
    .equ sh_banner_len, . - sh_banner
sh_ps1:    .ascii "malus> "
    .equ sh_ps1_len, . - sh_ps1
sh_help:   .ascii "help    this list\necho    print arguments\ncat     show a file (cat /config)\nls      list a directory (ls /etc)\ncd      change directory (cd /etc, cd ..)\npwd     print working directory\nversion print ABI version\nuptime  scheduler ticks\nps      process table\nfork    spawn a child\nclear   clear screen\nexit    stop the system\n"
    .equ sh_help_len, . - sh_help
sh_unknown: .ascii "unknown command\n"
    .equ sh_unknown_len, . - sh_unknown
sh_nofile:  .ascii "cat: cannot open\n"
    .equ sh_nofile_len, . - sh_nofile
sh_badcd:   .ascii "cd: no such directory\n"
    .equ sh_badcd_len, . - sh_badcd
sh_ps_out:  .ascii "  PID STATE    CR3      GEN\n  1   Running  0x40000000 0\n"
    .equ sh_ps_out_len, . - sh_ps_out
    .global user_shell_end
user_shell_end:

    /* ---- preempt demo: two ring-3 spinners, one per address space ----
     * Pure callee-saved counter, no stack use, no syscalls: the timer stub
     * can interrupt at any instruction and the full frame round-trips.  r12
     * is seeded per process before first entry; each tick it grows, and the
     * kernel prints the saved value on every switch.  Two independent r12
     * streams prove the register image was restored per process, not shared.
     * A tiny delay loop keeps the serial line from being flooded: the counter
     * advances in visible steps between timer preemptions. */
    .align 16
    .global user_spin
    .type user_spin, @function
user_spin:
    /* r12 arrives seeded from sched_core (distinct high word per process).
     * Never reset it here — that would erase the per-process identity and
     * make two address spaces look like one stream. */
1:  incq %r12
    movq $20000, %r13
2:  decq %r13
    jnz 2b
    jmp 1b
    .size user_spin, .-user_spin
    .global user_spin_end
user_spin_end:

    /* ---- lifecycle demo: a spinner that voluntarily exits ----
     * Behaves like user_spin for a few rounds (so the serial trace shows it
     * being preempted normally), then loads an exit code into rax and traps
     * to ring 0 with `int $0x80`.  r14 counts the remaining rounds; r12 keeps
     * the per-process identity so the trace stays self-checking.  Once the
     * trap fires this process never returns — the kernel retires it and
     * iretqs into the surviving parent. */
    .align 16
    .global user_exit_spin
    .type user_exit_spin, @function
user_exit_spin:
    movq $6, %r14                   /* six spin rounds before exit */
1:  incq %r12
    movq $20000, %r13
2:  decq %r13
    jnz 2b
    decq %r14
    jnz 1b
    movabsq $0xFEEDFACEDEADBEEF, %rax  /* exit code */
    int $0x80                       /* voluntary exit -> user_exit_dispatch */
    hlt                             /* unreachable: never resumed */
3:  jmp 3b
    .size user_exit_spin, .-user_exit_spin
    .global user_exit_spin_end
user_exit_spin_end:

    /* ---- blocking-wait demo: parent that sleeps in wait, then reports ----
     * Parent spins only 2 rounds, then rax=OP_WAIT(11), rdi=child_pid,
     * `int $0x80` -> the kernel puts it to SLEEPING (frame preserved).  When
     * the child exits, the kernel wakes it, injects the exit code into rax,
     * and iretqs back here to the instruction after the trap.  It then moves
     * rax->rdi and traps with rax=OP_IDENTITY(2) so the kernel prints the
     * recovered code.  Finally it spins forever, proving it was resumed. */
    .align 16
    .global user_wait_parent
    .type user_wait_parent, @function
user_wait_parent:
    /* No spin: call wait immediately so the parent is SLEEPING before the
     * child's longer spin finishes and exits — that ordering is what proves
     * the wakeup (not the fast-path reap) did the work. */
    movq $2, %rdi                   /* rdi = child pid to wait on */
    movq $11, %rax                  /* OP_WAIT */
    int $0x80                       /* -> kernel suspends us */
    /* Resumed: rax now holds the child's exit code, injected by the kernel. */
    movq %rax, %rdi                 /* print the recovered code */
    movq $2, %rax                   /* OP_IDENTITY */
    int $0x80                       /* -> kernel prints rdi */
    /* Spin forever after resume — proves the parent is alive with no fault. */
3:  incq %r12
    movq $20000, %r13
4:  decq %r13
    jnz 4b
    jmp 3b
    .size user_wait_parent, .-user_wait_parent
    .global user_wait_parent_end
user_wait_parent_end:

    /* ---- blocking-wait demo: child that spins longer, then exits ----
     * Spin 8 rounds (longer than the parent's 2) so the parent is already
     * asleep in wait before this exit fires — that is what proves the
     * wakeup (not the fast-path reap) did the work. */
    .align 16
    .global user_wait_child
    .type user_wait_child, @function
user_wait_child:
    movq $8, %r14
1:  incq %r12
    movq $20000, %r13
2:  decq %r13
    jnz 2b
    decq %r14
    jnz 1b
    movabsq $0xDEADBEEFCAFEBABE, %rax  /* exit code */
    int $0x80                       /* -> kernel wakes the sleeping parent */
    hlt
3:  jmp 3b
    .size user_wait_child, .-user_wait_child
    .global user_wait_child_end
user_wait_child_end:

    /* ---- nice demo: process A, a plain Interactive spinner ----
     * Never changes class; it is the stable reference whose share should
     * grow once process B downgrades itself. */
    .align 16
    .global user_nice_a
    .type user_nice_a, @function
user_nice_a:
1:  incq %r12
    movq $20000, %r13
2:  decq %r13
    jnz 2b
    jmp 1b
    .size user_nice_a, .-user_nice_a
    .global user_nice_a_end
user_nice_a_end:

    /* ---- nice demo: process B, re-nices itself mid-run ----
     * Spins 3 rounds (so the trace shows the initial ~1:1 share), then:
     *   OP_NICE(rax=13, rdi=CLASS_BACKGROUND=0) -> legal downgrade;
     *   OP_NICE(rax=13, rdi=CLASS_INTERACTIVE=3) -> illegal escalation,
     *   refused by the P0 rule and counted.  r15 guards "only once". */
    .align 16
    .global user_nice_b
    .type user_nice_b, @function
user_nice_b:
    movq $3, %r14
1:  incq %r12
    movq $20000, %r13
2:  decq %r13
    jnz 2b
    decq %r14
    jnz 1b
    cmpq $0, %r15
    jnz 5f
    movq $1, %r15
    /* legal downgrade: Background (0) */
    movq $0, %rdi
    movq $13, %rax
    int $0x80
    /* illegal escalation: Interactive (3) — must be refused */
    movq $3, %rdi
    movq $13, %rax
    int $0x80
5:  incq %r12
    movq $20000, %r13
3:  decq %r13
    jnz 3b
    jmp 5b
    .size user_nice_b, .-user_nice_b
    .global user_nice_b_end
user_nice_b_end:

    /* ---- pi demo: Low, the Background lock owner ----
     * Acquires the mutex (OP_LOCK=14), reports 6 rounds of its critical
     * section via OP_IDENTITY (=2) with r12 in rdi, then OP_UNLOCK (=15).
     * While High waits, the kernel borrows Interactive for this process, so
     * the critical section drains at high priority.  r15 guards one-shot. */
    .align 16
    .global user_pi_low
    .type user_pi_low, @function
user_pi_low:
    movq $14, %rax          /* OP_LOCK */
    int $0x80
    movq $6, %r14
40: incq %r12
    movq %r12, %rdi
    movq $2, %rax           /* OP_IDENTITY: report progress + effective class */
    int $0x80
    movq $20000, %r13
41: decq %r13
    jnz 41b
    decq %r14
    jnz 40b
    movq $15, %rax          /* OP_UNLOCK: return the borrowed class */
    int $0x80
42: incq %r12
    movq $20000, %r13
43: decq %r13
    jnz 43b
    jmp 42b
    .size user_pi_low, .-user_pi_low
    .global user_pi_low_end
user_pi_low_end:

    /* ---- pi demo: High, the Interactive contender ----
     * Spins 3 rounds so Low grabs the lock first, then OP_LOCK.  The trap
     * puts it SLEEPING; on wake it iretqs back here, re-issues OP_LOCK (now
     * the lock was handed to it), spins 4 rounds in the critical section,
     * unlocks, then spins forever.  r15 guards the one-shot acquisition. */
    .align 16
    .global user_pi_high
    .type user_pi_high, @function
user_pi_high:
    movq $3, %r14
44: incq %r12
    movq $20000, %r13
45: decq %r13
    jnz 45b
    decq %r14
    jnz 44b
    cmpq $0, %r15
    jnz 49f
    movq $1, %r15
    movq $14, %rax          /* OP_LOCK -> blocks, sleep, wake, re-lock */
    int $0x80
    movq $4, %r14
46: incq %r12
    movq $20000, %r13
47: decq %r13
    jnz 47b
    decq %r14
    jnz 46b
    movq $15, %rax          /* OP_UNLOCK */
    int $0x80
49: incq %r12
    movq $20000, %r13
48: decq %r13
    jnz 48b
    jmp 49b
    .size user_pi_high, .-user_pi_high
    .global user_pi_high_end
user_pi_high_end:

    /* ---- pic demo: L holds lock A (id 0), reports 6 critical rounds, unlocks ----
     * OP_LOCK=14 / OP_UNLOCK=15 / OP_IDENTITY=2; lock id in RDI.
     * Labels 50-59 keep clear of pi demo's 40-49. */
    .align 16
    .global user_pic_l
    .type user_pic_l, @function
user_pic_l:
    movq $0, %rdi           /* lock A */
    movq $14, %rax          /* OP_LOCK */
    int $0x80
    movq $6, %r14
50: incq %r12
    movq %r12, %rdi
    movq $2, %rax           /* OP_IDENTITY: report r12 + effective */
    int $0x80
    movq $30000, %r13
51: decq %r13
    jnz 51b
    decq %r14
    jnz 50b
    movq $0, %rdi           /* lock A */
    movq $15, %rax          /* OP_UNLOCK: unwind the chain */
    int $0x80
52: incq %r12
    movq $30000, %r13
53: decq %r13
    jnz 53b
    jmp 52b
    .size user_pic_l, .-user_pic_l
    .global user_pic_l_end
user_pic_l_end:

    /* ---- pic demo: M holds lock B (id 1) then waits on A (id 0) ----
     * After wake it owns A: unlock A, then unlock B (hands to virtual H),
     * then spin forever.  r15 guards the one-shot sequence. */
    .align 16
    .global user_pic_m
    .type user_pic_m, @function
user_pic_m:
    /* let L grab A first */
    movq $2, %r14
54: incq %r12
    movq $20000, %r13
55: decq %r13
    jnz 55b
    decq %r14
    jnz 54b
    cmpq $0, %r15
    jnz 59f
    movq $1, %r15
    movq $1, %rdi           /* lock B */
    movq $14, %rax          /* OP_LOCK -> H injection boosts M */
    int $0x80
    movq $1, %r14
56: incq %r12
    movq $20000, %r13
57: decq %r13
    jnz 57b
    decq %r14
    jnz 56b
    movq $0, %rdi           /* lock A: blocks, transitively boosts L */
    movq $14, %rax
    int $0x80
    movq $0, %rdi           /* unlock A (owned after handoff) */
    movq $15, %rax
    int $0x80
    movq $1, %rdi           /* unlock B -> hand to virtual H */
    movq $15, %rax
    int $0x80
59: incq %r12
    movq $30000, %r13
58: decq %r13
    jnz 58b
    jmp 59b
    .size user_pic_m, .-user_pic_m
    .global user_pic_m_end
user_pic_m_end:
"#,
    options(att_syntax),
);
