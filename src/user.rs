// SPDX-License-Identifier: GPL-3.0-only
//! # User execution entities
//!
//! Turns an actor into a ring-3 process on a single address space: the page
//! table already maps the kernel (U/S=0) and one user page (U/S=1); hardware
//! CPL enforces the boundary.  Enter via `iretq` (cross-privilege: it switches
//! to the ring-3 stack), return via `syscall`/`sysretq` through the native
//! Gate.  No contract can be bypassed by choosing a different entry shape.

use crate::io;
use crate::paging_core::UserFrame;
use crate::paging;

const MSR_STAR: u32 = 0xC0000081;
const MSR_LSTAR: u32 = 0xC0000082;
const MSR_SFMASK: u32 = 0xC0000084;
const MSR_GS_BASE: u32 = 0xC0000101;
const MSR_KERNEL_GS_BASE: u32 = 0xC0000102;

// SYSRETQ selector arithmetic lives in `gdt_core` with host tests so a GDT
// reorder cannot silently swap CS/SS again.
use crate::gdt_core::{KERNEL_CS, SYSRET_BASE, USER_CS, USER_SS};

static USER_SYSCALLS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);
static ENTERED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[inline(always)]
unsafe fn wrmsr(msr: u32, value: u64) {
    core::arch::asm!(
        "wrmsr",
        in("ecx") msr,
        in("eax") value as u32,
        in("edx") (value >> 32) as u32,
        options(nostack, preserves_flags)
    );
}

/// Program the syscall transfer and the GS-based stack switch.
pub unsafe fn init_syscall() {
    extern "C" { fn syscall_entry(); }
    wrmsr(MSR_STAR, (SYSRET_BASE << 48) | (KERNEL_CS << 32));
    wrmsr(MSR_LSTAR, syscall_entry as usize as u64);
    wrmsr(MSR_SFMASK, 1 << 9); // clear IF on entry: no re-entry before stack switch

    // TCB: slot 0 = saved user rsp, slot 8 = kernel stack top.  swapgs makes
    // GS point here on syscall entry; on ring 3, GS holds the user value.
    static mut TCB: [u64; 4] = [0; 4];
    extern "C" { static boot_stack_top: u8; }
    TCB[1] = core::ptr::addr_of!(boot_stack_top) as u64;
    wrmsr(MSR_GS_BASE, 0);
    wrmsr(MSR_KERNEL_GS_BASE, core::ptr::addr_of_mut!(TCB) as usize as u64);
}

/// Copy the user program into the mapped user page.
pub unsafe fn prepare_user() -> bool {
    extern "C" {
        fn user_program();
        fn user_program_end();
        fn user_violation();
        fn user_violation_end();
        #[cfg(feature = "user_pf_demo")]
        fn user_demand_program();
        #[cfg(feature = "user_pf_demo")]
        fn user_demand_program_end();
        #[cfg(feature = "cow_demo")]
        fn user_cow_program();
        #[cfg(feature = "cow_demo")]
        fn user_cow_program_end();
        #[cfg(feature = "fork_demo")]
        fn user_fork_parent();
        #[cfg(feature = "fork_demo")]
        fn user_fork_parent_end();
        #[cfg(feature = "fork_demo")]
        fn user_fork_child();
        #[cfg(feature = "fork_demo")]
        fn user_fork_child_end();
    }
    #[cfg(not(any(feature = "space_demo", feature = "fork_demo")))]
    if !paging::install_user_page() {
        io::raw_str("[user] install_user_page FAILED\n");
        return false;
    }
    #[cfg(feature = "disk_exec")]
    {
        // A genuine ELF64 program image, produced by tools/make_elf.py from
        // programs/hello.s and embedded at build time.  This exercises the
        // exact same loader path a disk-loaded binary will use once the
        // kernel has an ISO9660 reader.
        #[cfg(feature = "sysinfo_exec")]
        static HELLO_ELF: &[u8] = include_bytes!(
            "../../../Maluk/programs/sysinfo.elf");
        #[cfg(not(feature = "sysinfo_exec"))]
        static HELLO_ELF: &[u8] = include_bytes!(
            "../../../Maluk/programs/hello.elf");
        if !paging::install_user_page() {
            io::raw_str("[user] user-page setup failed\n");
            return false;
        }
        let dst = paging::user_code_frame() as *mut u8;
        let page = core::ptr::slice_from_raw_parts_mut(dst, 4096);
        let loaded = match crate::elf_loader::load(
            HELLO_ELF, paging::user_code_vaddr(), &mut *page) {
            Ok(l) => l,
            Err(_) => { io::raw_str("[user] ELF load failed\n"); return false; }
        };
        io::raw_str("[user] ELF program loaded: bytes=");
        io::raw_u64(loaded.bytes as u64);
        io::raw_str(" entry=+0x");
        io::raw_u64(loaded.entry);
        io::raw_byte(b'\n');
        return true;
    }

    #[cfg(feature = "elf_demo")]
    {
        extern "C" { fn user_syscall_program(); fn user_syscall_program_end(); }
        if !paging::install_user_page() {
            io::raw_str("[user] user-page setup failed\n");
            return false;
        }
        let src = user_syscall_program as *const u8;
        let end = user_syscall_program_end as *const u8;
        let len = end.offset_from(src) as usize;
        let mut code = [0u8; 392];
        if len == 0 || len > code.len() {
            io::raw_str("[user] program too large for ELF image\n");
            return false;
        }
        unsafe { core::ptr::copy_nonoverlapping(src, code[..len].as_mut_ptr(), len) };
        // Wrap the raw program in a genuine ELF64 image, then parse it back
        // with the same loader a disk-loaded binary would use.
        let image = crate::elf_core::build_image(&code, paging::user_code_vaddr(),
                                                  paging::user_code_vaddr());
        let segs = match crate::elf_core::load_segments(&image, 8) {
            Ok(s) => s,
            Err(_) => { io::raw_str("[user] ELF parse failed\n"); return false; }
        };
        let dst = paging::user_code_frame() as *mut u8;
        let mut loaded = 0;
        for seg in segs.iter().flatten() {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    image.as_ptr().add(seg.offset),
                    dst.add((seg.vaddr - paging::user_code_vaddr()) as usize),
                    seg.filesz,
                );
            }
            loaded += seg.filesz;
        }
        io::raw_str("[user] ELF loaded, bytes=");
        io::raw_u64(loaded as u64);
        io::raw_byte(b'\n');
        return true;
    }
    #[cfg(feature = "shell_demo")]
    {
        extern "C" { fn user_shell(); fn user_shell_end(); }
        if !paging::install_user_page() {
            io::raw_str("[user] user-page setup failed\n");
            return false;
        }
        let src = user_shell as *const u8;
        let end = user_shell_end as *const u8;
        let len = end.offset_from(src) as usize;
        if len == 0 || len > 4 * 4096 {
            io::raw_str("[user] shell too large\n");
            return false;
        }
        core::ptr::copy_nonoverlapping(src, paging::user_code_frame() as *mut u8, len);
        io::raw_str("[user] shell loaded, bytes=");
        io::raw_u64(len as u64);
        io::raw_byte(b'\n');
        return true;
    }
    #[cfg(feature = "space_demo")]
    {
        extern "C" { fn user_program_b(); fn user_program_b_end(); }
        if !crate::spaces::build_all() {
            io::raw_str("[user] space build failed\n");
            return false;
        }
        copy_program(user_program as *const u8, user_program_end as *const u8,
                     crate::spaces::code_frame(0));
        copy_program(user_program_b as *const u8, user_program_b_end as *const u8,
                     crate::spaces::code_frame(1));
        return true;
    }
    #[cfg(feature = "fork_demo")]
    {
        // Only build space0 now; space1 stays free so OP_FORK can clone it.
        // Its code frame is static storage, so the child program can be copied
        // in even before the space is built.
        if !crate::spaces::build_one(0) {
            io::raw_str("[user] fork: space build failed\n");
            return false;
        }
        copy_program(user_fork_parent as *const u8, user_fork_parent_end as *const u8,
                     crate::spaces::code_frame(0));
        copy_program(user_fork_child as *const u8, user_fork_child_end as *const u8,
                     crate::spaces::code_frame(1));
        // The shared COW page lives only in space0 for now.  OP_FORK clones
        // space0's PTEs into space1, so the child inherits the same frame.
        const FORK_MAGIC: u64 = 0x1122_3344_5566_7788;
        if !crate::pf::cow_setup_in_space(0, FORK_MAGIC) {
            io::raw_str("[user] fork: cow page setup failed\n");
            return false;
        }
        return true;
    }
    #[cfg(not(feature = "space_demo"))]
    {
        #[cfg(feature = "cow_demo")]
        let (src, end) = (user_cow_program as *const u8,
                          user_cow_program_end as *const u8);
        #[cfg(all(not(feature = "cow_demo"), feature = "user_pf_demo"))]
        let (src, end) = (user_demand_program as *const u8,
                          user_demand_program_end as *const u8);
        #[cfg(all(not(feature = "cow_demo"), not(feature = "user_pf_demo"),
                    feature = "user_fault_demo"))]
        let (src, end) = (user_violation as *const u8, user_violation_end as *const u8);
        #[cfg(all(not(feature = "cow_demo"), not(feature = "user_pf_demo"),
                    not(feature = "user_fault_demo")))]
        let (src, end) = (user_program as *const u8, user_program_end as *const u8);
        let len = end.offset_from(src) as usize;
        let dst = paging::user_code_frame() as *mut u8;
        io::raw_str("[user] program len="); io::raw_u64(len as u64);
        io::raw_str(" dst="); io::raw_u64(dst as u64); io::raw_byte(b'\n');
        if len == 0 || len > 4096 {
            io::raw_str("[user] bad length\n");
            return false;
        }
        core::ptr::copy_nonoverlapping(src, dst, len);
        true
    }
}

unsafe fn copy_program(src: *const u8, end: *const u8, dst_frame: u64) -> bool {
    let len = end.offset_from(src) as usize;
    if len == 0 || len > 4096 {
        return false;
    }
    core::ptr::copy_nonoverlapping(src, dst_frame as *mut u8, len);
    true
}

/// Enter ring 3.  Cross-privilege `iretq` pops all five frame words and loads
/// the ring-3 stack.  Never returns.
pub unsafe fn enter_user() -> ! {
    enter_user_at(paging::user_code_vaddr())
}

/// Enter ring 3 at an arbitrary ELF entry point.  Used by the multi-segment
/// exec path, whose entry comes from the ELF header rather than the fixed
/// user-code base.
pub unsafe fn enter_user_at(entry: u64) -> ! {
    enter_user_at_with_stack(entry, paging::user_stack_top())
}

/// Enter ring 3 at `entry` with an explicit user stack.  The ELF exec path
/// maps its own stack frame into the space, so the caller must supply the
/// matching virtual address; `enter_user_at` uses the legacy fixed stack.
pub unsafe fn enter_user_at_with_stack(entry: u64, stack_top: u64) -> ! {
    extern "C" {
        fn user_jump(frame: *const UserFrame) -> !;
    }
    #[cfg(any(feature = "space_demo", feature = "fork_demo"))]
    {
        crate::spaces::switch(0);
        io::raw_str("[user] space0 CR3 loaded\n");
    }
    let frame = UserFrame::new(
        entry,
        USER_CS & !3, // GDT index 4, user code; +RPL3 -> 0x23
        stack_top,
        USER_SS & !3, // GDT index 3, user data; +RPL3 -> 0x1b
    );
    ENTERED.store(true, core::sync::atomic::Ordering::Relaxed);
    user_jump(&frame)
}

/// Kernel half of a syscall.  The Gate is the only authority: every user call
/// is translated onto a native operation, and unknown opcodes are refused.
#[unsafe(no_mangle)]
pub extern "C" fn syscall_dispatch(frame_base: u64) -> u64 {
    use crate::syscalls::*;
    static mut FDS: FdTable = FdTable::new();
    static mut PROCS: crate::process_core::ProcessTable =
        crate::process_core::ProcessTable::new();
    static mut VM: crate::vmm_core::Vmm = crate::vmm_core::Vmm::new();
    // Current working directory, as a VFS node id.  This demo has a single
    // ring-3 execution context (the shell), so cwd is global here; a future
    // multi-task scheduler would move this field into the current Process.
    static mut CWD: u32 = crate::vfs_core::ROOT;
    #[cfg(feature = "fork_demo")]
    static mut FORK_CHILD: usize = usize::MAX;
    let n = USER_SYSCALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed) + 1;
    let opcode = unsafe { *(frame_base as *const u64) }; // slot 0: rax
    let arg = unsafe { *((frame_base + 8) as *const u64) }; // slot 1: rdi
    let a1 = unsafe { *((frame_base + 16) as *const u64) }; // slot 2: rsi
    let a2 = unsafe { *((frame_base + 24) as *const u64) }; // slot 3: rdx
    if n <= 8 {
        io::raw_str("[syscall] n="); io::raw_u64(n);
        io::raw_str(" op="); io::raw_u64(opcode);
        io::raw_str(" rdi="); io::raw_u64(arg);
        io::raw_str(" rsi="); io::raw_u64(a1);
        io::raw_str(" rdx="); io::raw_u64(a2);
        io::raw_byte(b'\n');
    }
    // opcode 0 == exit: report and halt in kernel mode.
    if opcode == OP_EXIT {
        io::raw_str("[user] ring-3 program exited; syscalls=");
        io::raw_u64(n - 1);
        io::raw_str(" entered=");
        io::raw_u64(entered() as u64);
        io::raw_byte(b'\n');
        loop { unsafe { core::arch::asm!("hlt", options(nostack)) }; }
    }
    // opcode 3 == open: resolve a path relative to cwd with the caller's grant.
    if opcode == OP_OPEN {
        let path = unsafe {
            core::slice::from_raw_parts(arg as *const u8, 32)
        };
        let end = path.iter().position(|b| *b == 0).unwrap_or(path.len());
        let store = unsafe { &mut *core::ptr::addr_of_mut!(crate::storage::STORE) };
        let grant = 0b111; // the demo's declared intent
        match store.vfs.resolve_from(unsafe { CWD }, &path[..end], grant) {
            Ok(id) => {
                let fd = unsafe { (*core::ptr::addr_of_mut!(FDS)).insert(id, grant) };
                return fd.map(|f| f as u64).unwrap_or(DENIED);
            }
            Err(_) => return DENIED,
        }
    }
    // opcode 16 == chdir(path): resolve relative to cwd; target must be a
    // directory.  On success commit the new cwd node; otherwise DENIED.
    if opcode == OP_CHDIR {
        let path = unsafe { core::slice::from_raw_parts(arg as *const u8, 32) };
        let end = path.iter().position(|b| *b == 0).unwrap_or(path.len());
        let store = unsafe { &mut *core::ptr::addr_of_mut!(crate::storage::STORE) };
        match store.vfs.resolve_from(unsafe { CWD }, &path[..end], 0b111) {
            Ok(id) if store.vfs.nodes[id as usize].kind == crate::vfs_core::Kind::Dir => {
                unsafe { CWD = id; }
                return 0;
            }
            _ => return DENIED,
        }
    }
    // opcode 17 == getcwd(buf, len): render cwd as an absolute path into the
    // user buffer; returns byte length (excluding NUL) or DENIED.
    if opcode == OP_GETCWD {
        let buf = unsafe { core::slice::from_raw_parts_mut(arg as *mut u8, a1 as usize) };
        let store = unsafe { &mut *core::ptr::addr_of_mut!(crate::storage::STORE) };
        return match store.vfs.path_of(unsafe { CWD }, buf) {
            Ok(n) => n as u64,
            Err(_) => DENIED,
        };
    }
    // opcode 4 == read(fd, buf, len): re-check the fd's grant.
    if opcode == OP_READ {
        let (id, grant) = match unsafe { (*core::ptr::addr_of!(FDS)).get(arg) } {
            Ok(v) => v,
            Err(_) => return DENIED,
        };
        let store = unsafe { &mut *core::ptr::addr_of_mut!(crate::storage::STORE) };
        let buf = unsafe { core::slice::from_raw_parts_mut(a1 as *mut u8, a2 as usize) };
        match store.read(id, buf, grant) {
            Ok(n) => return n as u64,
            Err(_) => return DENIED,
        }
    }
    // opcode 1 == write(fd, buf, len): only stdout is wired for now.
    if opcode == OP_WRITE {
        if arg != FD_STDOUT { return DENIED; }
        let bytes = unsafe { core::slice::from_raw_parts(a1 as *const u8, a2 as usize) };
        #[cfg(not(feature = "shell_demo"))]
        io::raw_str("[user] write: ");
        io::raw_bytes(bytes);
        return a2;
    }
    // opcode 6 == getc: non-blocking COM1 poll.  Returns 0 when idle, so a
    // shell can spin without a timer or interrupt dependency.
    if opcode == OP_GETC {
        return io::serial_try_get().map(|b| b as u64).unwrap_or(0);
    }
    // opcode 7 == readdir(path, buf, len): write newline-separated child
    // names into the user buffer.  Traversal still goes through the VFS grant.
    if opcode == OP_READDIR {
        let path = unsafe { core::slice::from_raw_parts(arg as *const u8, 32) };
        let end = path.iter().position(|b| *b == 0).unwrap_or(path.len());
        let store = unsafe { &mut *core::ptr::addr_of_mut!(crate::storage::STORE) };
        let dir = match store.vfs.resolve_from(unsafe { CWD }, &path[..end], 0b111) {
            Ok(id) => id,
            Err(_) => return DENIED,
        };
        let out = unsafe { core::slice::from_raw_parts_mut(a1 as *mut u8, a2 as usize) };
        let mut used = 0;
        for i in 0..crate::vfs_core::MAX_NODES {
            if used >= out.len() { break; }
            let node = &store.vfs.nodes[i];
            if !node.used || node.parent != dir || i == 0 { continue; }
            let name = node.name();
            if used + name.len() + 1 > out.len() { break; }
            out[used..used + name.len()].copy_from_slice(name);
            used += name.len();
            out[used] = b'\n';
            used += 1;
        }
        return used as u64;
    }
    // opcode 9 == fork: create a child process.
    if opcode == OP_FORK {
        let procs = unsafe { &mut *core::ptr::addr_of_mut!(PROCS) };
        if procs.get(1).is_err() {
            #[cfg(feature = "fork_demo")]
            let _ = procs.spawn(0, unsafe { crate::spaces::cr3(0) }); // PID 1 = init, real space
            #[cfg(not(feature = "fork_demo"))]
            let _ = procs.spawn(0, 0); // PID 1 = init (legacy)
        }
        #[cfg(feature = "fork_demo")]
        {
            // Real fork: clone space0's page table into a fresh space1.  The
            // child inherits the shared COW page (same frame, COW bit set in
            // both tables).  Then point the child's code/stack PTEs at its own
            // frames so USER_VBASE runs the child program on its own stack.
            let child = match unsafe { crate::spaces::fork_space(0) } {
                Some(c) => c,
                None => {
                    io::raw_str("[fork] no free address space\n");
                    return DENIED;
                }
            };
            unsafe {
                let child_pt = crate::spaces::pt_frame(child);
                // Code PTE: child's own code frame, present+user+writable.
                let code = crate::spaces::code_frame(child)
                    | crate::paging_core::PRESENT
                    | crate::paging_core::WRITABLE
                    | crate::paging_core::USER;
                crate::spaces::set_pte_in(child_pt, crate::spaces::USER_VBASE, code);
                // Stack PTE: child's own stack frame.
                let stack = crate::spaces::stack_frame(child)
                    | crate::paging_core::PRESENT
                    | crate::paging_core::WRITABLE
                    | crate::paging_core::USER;
                crate::spaces::set_pte_in(child_pt,
                    crate::spaces::USER_VBASE + crate::paging_core::PAGE, stack);
            }
            let child_cr3 = unsafe { crate::spaces::cr3(child) };
            io::raw_str("[fork] child space="); io::raw_u64(child as u64);
            io::raw_str(" cr3="); io::raw_u64(child_cr3);
            io::raw_str(" forks="); io::raw_u64(procs.forks as u64);
            io::raw_byte(b'\n');
            let pid = match procs.fork(1, child_cr3) {
                Ok(p) => p,
                Err(_) => return DENIED,
            };
            // Remember which space is the child so OP_EXEC can switch into it
            // after the parent has done its COW write.  (Single-core demo: no
            // true concurrent scheduling — the two halves run in sequence.)
            unsafe { FORK_CHILD = child; }
            io::raw_str("[fork] child ready, pid="); io::raw_u64(pid as u64);
            io::raw_byte(b'\n');
            return pid as u64; // parent sees child pid
        }
        #[cfg(not(feature = "fork_demo"))]
        {
            // No fork demo active: share the parent's CR3 (legacy behaviour).
            let cr3 = unsafe { crate::spaces::cr3(0) };
            return procs.fork(1, cr3).map(|p| p as u64).unwrap_or(DENIED);
        }
    }
    // opcode 10 == exec: bump the generation of PID 1, resetting its image.
    if opcode == OP_EXEC {
        #[cfg(feature = "fork_demo")]
        {
            // Parent finished its COW write; switch into the forked child and
            // reset sysretq RIP to USER_VBASE, which resolves to the child's
            // code frame (running user_fork_child).
            let child = unsafe { FORK_CHILD };
            if child == usize::MAX {
                io::raw_str("[fork] exec before fork\n");
                return DENIED;
            }
            unsafe {
                *((frame_base + 4 * 8) as *mut u64) = crate::spaces::USER_VBASE;
                crate::spaces::switch(child);
            }
            io::raw_str("[fork] switched into child space=");
            io::raw_u64(child as u64);
            io::raw_byte(b'\n');
            return 0;
        }
        #[cfg(not(feature = "fork_demo"))]
        {
            let procs = unsafe { &mut *core::ptr::addr_of_mut!(PROCS) };
            let cr3 = unsafe { crate::spaces::cr3(0) };
            return match procs.exec(1, cr3) {
                Ok(()) => procs.get(1).map(|p| p.generation).unwrap_or(0),
                Err(_) => DENIED,
            };
        }
    }
    // opcode 11 == wait: reap our oldest zombie child.
    if opcode == OP_WAIT {
        let procs = unsafe { &mut *core::ptr::addr_of_mut!(PROCS) };
        return procs.wait(1).map(|(_pid, code)| code).unwrap_or(DENIED);
    }
    // opcode 12 == yield: a voluntary scheduling point, exercised through
    // the process table so the state transition is real.
    if opcode == OP_YIELD {
        let procs = unsafe { &mut *core::ptr::addr_of_mut!(PROCS) };
        if procs.get(1).is_ok() {
            let _ = procs.yield_cpu(1);
            let _ = procs.schedule(1);
        }
        return 0;
    }
    // opcode 8 == uptime: raw TSC.  Works even when the preemptive runtime
    // was never installed (shell boot path), and does not pretend to be a
    // wall clock — the shell prints CPU cycles since reset.
    if opcode == OP_UPTIME {
        let hi: u32;
        let lo: u32;
        unsafe {
            core::arch::asm!("rdtsc", out("edx") hi, out("eax") lo,
                             options(nostack, preserves_flags));
        }
        return ((hi as u64) << 32) | lo as u64;
    }
    // opcode 5 == close(fd).
    if opcode == OP_CLOSE {
        return match unsafe { (*core::ptr::addr_of_mut!(FDS)).close(arg) } {
            Ok(()) => 0,
            Err(_) => DENIED,
        };
    }
    #[cfg(feature = "space_demo")]
    if n == 3 {
        // Process A finished its three calls.  Switch to process B's address
        // space.  sysretq then lands on the same virtual RIP (0x4000_0000),
        // which now resolves to B's code frame — a real CR3 switch.
        io::raw_str("[user] switching CR3 to space1 (process B)\n");
        // Reset the sysretq target to process B's entry.  Frame slot 4 is
        // the saved user RCX (RIP), restored just before sysretq.
        unsafe {
            *((frame_base + 4 * 8) as *mut u64) = crate::spaces::USER_VBASE;
            crate::spaces::switch(1);
        }
    }
    // opcode 2 == Identity: echo the version, independent of the argument.
    // Anything else is refused (0), never silently treated as a native op.
    if opcode == 2 {
        crate::identity::VERSION_CODE
    } else {
        0
    }
}

unsafe fn cpl() -> u64 {
    let cs: u64;
    core::arch::asm!("mov {}, cs", out(reg) cs, options(nostack));
    cs & 3
}

pub fn syscall_count() -> u64 {
    USER_SYSCALLS.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn entered() -> bool {
    ENTERED.load(core::sync::atomic::Ordering::Relaxed)
}

/// Boot path for the `user_demo` build.
pub fn demo() -> ! {
    io::raw_str("[user] preparing ring-3 process...\n");
    if !unsafe { prepare_user() } {
        io::raw_str("[user] user-page setup failed\n");
        loop { unsafe { core::arch::asm!("hlt", options(nostack)) }; }
    }
    #[cfg(feature = "cow_demo")]
    {
        const COW_MAGIC: u64 = 0x1122_3344_5566_7788;
        if !unsafe { crate::pf::cow_setup(COW_MAGIC) } {
            io::raw_str("[user] cow_setup failed\n");
            loop { unsafe { core::arch::asm!("hlt", options(nostack)) }; }
        }
    }
    unsafe { crate::idt::init() };
    unsafe { init_syscall() };
    unsafe { crate::tss::init() };
    io::raw_str("[user] TSS installed, ring0 stack ready\n");
    io::raw_str("[user] entering ring 3 via iretq\n");
    unsafe { enter_user() }
}
