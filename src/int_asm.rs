// SPDX-License-Identifier: GPL-3.0-only
//! # Interrupt assembly stubs
//!
//! The CPU enters an interrupt gate with RFLAGS, CS and RIP already pushed.
//! We push the remaining general-purpose registers to build a complete
//! `Context` on the current actor's stack, hand that stack pointer to Rust,
//! and get the *next* actor's stack pointer back.  Restoring and `iretq`
//! then resumes a different actor — that is the context switch, with no
//! separate mechanism and no cooperative yield.

core::arch::global_asm!(
    r#"
    .section .text, "ax"
    .align 16

    /* ---- periodic timer: vector 0x20 ---- */
    .global timer_entry
timer_entry:
    /* CPU already pushed: RIP, CS, RFLAGS (same privilege, no error code). */
    pushq %r15
    pushq %r14
    pushq %r13
    pushq %r12
    pushq %r11
    pushq %r10
    pushq %r9
    pushq %r8
    pushq %rbp
    pushq %rdi
    pushq %rsi
    pushq %rdx
    pushq %rcx
    pushq %rbx
    pushq %rax

    /* rdi = saved context pointer for Rust */
    movq %rsp, %rdi
    call timer_dispatch

    /* rax = next actor's saved context pointer.  Switch to its stack and
     * restore registers, then `iretq` back to wherever it was interrupted
     * (or to its synthetic entry frame).  This mirrors actor_start exactly. */
    movq NEXT_RSP(%rip), %rsp
    popq %rax
    popq %rbx
    popq %rcx
    popq %rdx
    popq %rsi
    popq %rdi
    popq %rbp
    popq %r8
    popq %r9
    popq %r10
    popq %r11
    popq %r12
    popq %r13
    popq %r14
    popq %r15
    sti                        /* ret leaves IF cleared; re-enable for the next actor */
    ret

    /* ---- first entry into an actor: jump via a full context restore ----
     * `rdi` = saved context base (the rax slot).  Mirrors timer_entry's
     * restore path exactly, so the first switch and every later one use
     * the same stack discipline. */
    .global actor_start
actor_start:
    /* rdi = top of the actor's stack.  Set it up as a fresh frame and
     * `call` into Rust; interrupts become enabled by sti on the first tick
     * via the timer gate, so no iretq trickery is needed for first entry. */
    movq %rdi, %rsp
    xorq %rbp, %rbp
    call actor_entry
1:  hlt
    jmp 1b

    /* ---- shared device IRQ gate: vectors 0x30-0x3f ----
     * A device interrupt does not switch actors.  It saves the register
     * image, lets the shim decode the vector and call the registered driver
     * handler, then restores and returns with iretq.  Each vector needs its
     * own stub because the CPU does not push the vector number itself; the
     * stubs push it before jumping into the common path. */
    .global irq_dispatch_entry
irq_dispatch_entry:
    /* rdi was pushed by the per-vector stub: the vector number. */
    pushq %r15
    pushq %r14
    pushq %r13
    pushq %r12
    pushq %r11
    pushq %r10
    pushq %r9
    pushq %r8
    pushq %rbp
    pushq %rdi
    pushq %rsi
    pushq %rdx
    pushq %rcx
    pushq %rbx
    pushq %rax

    movq %rsp, %rdi
    call irq_dispatch

    popq %rax
    popq %rbx
    popq %rcx
    popq %rdx
    popq %rsi
    popq %rdi
    popq %rbp
    popq %r8
    popq %r9
    popq %r10
    popq %r11
    popq %r12
    popq %r13
    popq %r14
    popq %r15
    addq $8, %rsp              /* drop the vector number pushed by the stub */
    iretq

    .macro IRQ_STUB hex, dec
    .global irq_stub_\dec
irq_stub_\dec:
    pushq $0x\hex
    jmp irq_dispatch_entry
    .endm

    IRQ_STUB 30, 30
    IRQ_STUB 31, 31
    IRQ_STUB 32, 32
    IRQ_STUB 33, 33
    IRQ_STUB 34, 34
    IRQ_STUB 35, 35
    IRQ_STUB 36, 36
    IRQ_STUB 37, 37
    IRQ_STUB 38, 38
    IRQ_STUB 39, 39
    IRQ_STUB 3a, 3a
    IRQ_STUB 3b, 3b
    IRQ_STUB 3c, 3c
    IRQ_STUB 3d, 3d
    IRQ_STUB 3e, 3e
    IRQ_STUB 3f, 3f

    /* ---- first entry via iretq: same path as every later switch ----
     * rdi = synthetic frame base (rax slot).  Pop the 15 saved GPRs, then
     * iretq consumes RIP/CS/RFLAGS and lands on the actor stack with IF=1
     * from the synthetic frame.  Identical to timer_entry's restore tail. */
    .global enter_iretq
enter_iretq:
    movq %rdi, %rsp
    popq %rax
    popq %rbx
    popq %rcx
    popq %rdx
    popq %rsi
    popq %rdi
    popq %rbp
    popq %r8
    popq %r9
    popq %r10
    popq %r11
    popq %r12
    popq %r13
    popq %r14
    popq %r15
    iretq

    /* ---- iretq -> Rust trampoline ----
     * The synthetic frame's rip points here.  iretq lands with RSP at the
     * actor's stack top; we only call Rust (which pushes its own return
     * address) and never touch RSP ourselves. */
    .global actor_thunk
actor_thunk:
    sti                        /* ret does not restore RFLAGS; enable ticks */
    call actor_entry
1:  hlt
    jmp 1b

    /* ---- #PF gate: vector 0x0E ----
     * Unlike the generic fault gate, this one can REPAIR and retry.  The CPU
     * pushes error code + RIP/CS/RFLAGS.  We save 15 GPRs on top; the error
     * code then sits at rsp+120.  After pf_dispatch returns true we restore
     * the GPRs, drop the error code and iretq back to the faulting instruction
     * so it re-executes against the newly installed mapping. */
    .global pf_entry
pf_entry:
    /* Both ring 0 and ring 3 arrive here with the error code at rsp+0.
     * With a loaded TSS the CPU switches to the ring-0 stack on a ring-3
     * fault, so the same save/dispatch/iretq sequence works for both: iretq
     * itself decides whether to also pop RSP/SS based on the saved CS RPL. */
    pushq %r15
    pushq %r14
    pushq %r13
    pushq %r12
    pushq %r11
    pushq %r10
    pushq %r9
    pushq %r8
    pushq %rbp
    pushq %rdi
    pushq %rsi
    pushq %rdx
    pushq %rcx
    pushq %rbx
    pushq %rax

    movq 120(%rsp), %rdi           /* error code */
    movq %cr2, %rsi                /* faulting linear address */
    call pf_dispatch

    testq %rax, %rax
    jz .Lpf_unhandled

    popq %rax
    popq %rbx
    popq %rcx
    popq %rdx
    popq %rsi
    popq %rdi
    popq %rbp
    popq %r8
    popq %r9
    popq %r10
    popq %r11
    popq %r12
    popq %r13
    popq %r14
    popq %r15
    addq $8, %rsp                  /* consume the error code */
    iretq                         /* retry the instruction that faulted */

.Lpf_unhandled:
    movq 120(%rsp), %rdi
    movq %cr2, %rsi
    call pf_unhandled

    /* ---- generic fault gate ----
     * #PF/#GPF/#UD push an error code before the CPU frame.  We normalise it
     * away so the Rust handler always sees the same Context layout. */
    .global fault_entry
fault_entry:
    /* A fault from ring 3 arrives on the user stack.  Without a loaded TSS
     * the handler would keep using that stack and double-fault.  Detect the
     * user CS (RPL 3) and copy the CPU frame onto the dedicated ring-0 stack
     * before touching anything else.  The frame at entry is:
     *   +0 error code, +8 RIP, +16 CS, +24 RFLAGS, +32 RSP, +40 SS. */
    movq 16(%rsp), %rax
    testq $3, %rax
    jz .Lfault_kernel
    movq %rsp, %r12            /* user frame base */
    movq $ring0_stack_top, %rsp
    subq $48, %rsp             /* room for error code + 5-frame */
    movq 0(%r12), %rax
    movq %rax, 0(%rsp)
    movq 8(%r12), %rax
    movq %rax, 8(%rsp)
    movq 16(%r12), %rax
    movq %rax, 16(%rsp)
    movq 24(%r12), %rax
    movq %rax, 24(%rsp)
    movq 32(%r12), %rax
    movq %rax, 32(%rsp)
    movq 40(%r12), %rax
    movq %rax, 40(%rsp)
.Lfault_kernel:
    addq $8, %rsp              /* discard the error code */
    pushq %r15
    pushq %r14
    pushq %r13
    pushq %r12
    pushq %r11
    pushq %r10
    pushq %r9
    pushq %r8
    pushq %rbp
    pushq %rdi
    pushq %rsi
    pushq %rdx
    pushq %rcx
    pushq %rbx
    pushq %rax
    movq %rsp, %rdi
    call fault_dispatch
    cli
1:  hlt
    jmp 1b
"#,
    options(att_syntax),
);

// Ring-3-capable timer stub.  Separate global_asm block so it is assembled
// only when a ring-3 demo is active: it calls `user_timer_dispatch`, provided
// by preempt.rs (preempt_demo) or lifecycle.rs (lifecycle_demo), never both.
#[cfg(any(feature = "preempt_demo", feature = "lifecycle_demo", feature = "wait_demo", feature = "nice_demo", feature = "pi_demo", feature = "pic_demo"))]
core::arch::global_asm!(
    r#"
    .section .text, "ax"
    .align 16

    /* ---- periodic timer taken FROM RING 3: vector 0x20, iretq return ----
     * A timer interrupt while CPL=3 makes the CPU switch to TSS.RSP0 and push
     * a FIVE-word frame: SS, RSP, RFLAGS, CS, RIP (top of stack = RIP).  The
     * ring0-only timer_entry is wrong here: it restores with `ret`, which
     * cannot reload CS/RPL or the user RSP.  This stub:
     *   - pushes 15 GPRs so the stack holds the full 160-byte frame
     *     (rax..r15, then rip/cs/rflags/rsp/ss) in sched_core's word order;
     *   - hands the frame base to Rust, which saves it, round-robins, copies
     *     the incoming frame back here and switches CR3 (kernel is mapped in
     *     every space, so code+stack stay live across CR3);
     *   - restores the GPRs and `iretq`s.  iretq sees CS RPL=3 and pops
     *     SS/RSP too, landing in the next process at ring 3.
     * The interrupt gate keeps IF off for the whole switch: atomic. */
    .global user_timer_entry
user_timer_entry:
    pushq %r15
    pushq %r14
    pushq %r13
    pushq %r12
    pushq %r11
    pushq %r10
    pushq %r9
    pushq %r8
    pushq %rbp
    pushq %rdi
    pushq %rsi
    pushq %rdx
    pushq %rcx
    pushq %rbx
    pushq %rax

    movq %rsp, %rdi                 /* rdi = 160-byte frame base */
    call user_timer_dispatch

    popq %rax
    popq %rbx
    popq %rcx
    popq %rdx
    popq %rsi
    popq %rdi
    popq %rbp
    popq %r8
    popq %r9
    popq %r10
    popq %r11
    popq %r12
    popq %r13
    popq %r14
    popq %r15
    iretq
"#,
    options(att_syntax),
);

// Ring-3 voluntary exit stub: `int $0x80` from CPL 3.  Same five-word CPU
// frame as a timer interrupt (SS/RSP/RFLAGS/CS/RIP on TSS.RSP0), so the same
// push-15-GPR / 160-byte-frame / iretq discipline applies.  The difference is
// semantic: the dispatch retires the current process and iretqs into the next
// one instead of saving the outgoing frame for a later resume.  Feature-gated
// because `user_exit_dispatch` only exists under lifecycle_demo.
#[cfg(any(feature = "lifecycle_demo", feature = "wait_demo", feature = "nice_demo", feature = "pi_demo", feature = "pic_demo"))]
core::arch::global_asm!(
    r#"
    .section .text, "ax"
    .align 16

    /* ---- voluntary process exit: vector 0x80 (DPL 3), iretq return ----
     * rax carries the exit code on entry.  The stub builds the same 160-byte
     * frame as the timer path, then calls Rust, which reads rax as the code,
     * marks the process Zombie, reaps it via the parent's wait, copies the
     * next runnable frame back here and switches CR3.  iretq lands in that
     * process at ring 3.  No PIC ack: `int` is a software trap, not an IRQ. */
    .global user_exit_entry
user_exit_entry:
    pushq %r15
    pushq %r14
    pushq %r13
    pushq %r12
    pushq %r11
    pushq %r10
    pushq %r9
    pushq %r8
    pushq %rbp
    pushq %rdi
    pushq %rsi
    pushq %rdx
    pushq %rcx
    pushq %rbx
    pushq %rax

    movq %rsp, %rdi                 /* rdi = 160-byte frame base */
    call user_exit_dispatch

    popq %rax
    popq %rbx
    popq %rcx
    popq %rdx
    popq %rsi
    popq %rdi
    popq %rbp
    popq %r8
    popq %r9
    popq %r10
    popq %r11
    popq %r12
    popq %r13
    popq %r14
    popq %r15
    iretq
"#,
    options(att_syntax),
);

// Desktop heartbeat stub.  The VBE desktop has no Runtime installed, so it
// cannot use the scheduler's timer_entry (which switches actor stacks).  This
// stub only advances the monotonic clock and acknowledges IRQ0, then iretqs
// straight back to the interrupted ring-0 desktop loop.  CPL stays 0: the
// CPU pushed RIP/CS/RFLAGS only, which iretq restores exactly.
#[cfg(feature = "vbe_desktop")]
core::arch::global_asm!(
    r#"
    .section .text, "ax"
    .align 16

    /* ---- desktop heartbeat: vector 0x20, ring 0, iretq return ----
     * Only caller-saved GPRs are preserved (the Rust call obeys SysV ABI).
     * `desktop_timer_tick` bumps the jiffy counter and sends EOI; no context
     * switch, so the desktop's `hlt` wakes, polls input once, then parks. */
    .global desktop_timer_entry
desktop_timer_entry:
    pushq %r11
    pushq %r10
    pushq %r9
    pushq %r8
    pushq %rax
    pushq %rcx
    pushq %rdx
    pushq %rsi
    pushq %rdi
    call desktop_timer_tick
    popq %rdi
    popq %rsi
    popq %rdx
    popq %rcx
    popq %rax
    popq %r8
    popq %r9
    popq %r10
    popq %r11
    iretq
"#,
    options(att_syntax),
);
