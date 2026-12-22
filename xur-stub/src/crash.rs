//! Logs a fatal signal (registers, faulting module, backtrace) before the
//! process dies.

use crate::LOG_PATH;

#[cfg(unix)]
pub(crate) fn install_crash_handler() {
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = crash_signal_handler as *const () as usize;
        sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        libc::sigaction(libc::SIGSEGV, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGBUS, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGABRT, &sa, std::ptr::null_mut());
    }
}

#[cfg(unix)]
unsafe extern "C" fn crash_signal_handler(
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    _ctx: *mut libc::c_void,
) {
    use std::io::Write;

    let fault_addr = if info.is_null() {
        0u64
    } else {
        unsafe { (*info).si_addr() as u64 }
    };
    let sig_name = match sig {
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGBUS => "SIGBUS",
        libc::SIGABRT => "SIGABRT",
        _ => "SIGNAL",
    };

    // Extract rip and registers from platform-specific ucontext.
    #[cfg(target_os = "linux")]
    let (rip, reg_dump) = {
        if _ctx.is_null() {
            (0u64, String::new())
        } else {
            let uctx = _ctx as *const libc::ucontext_t;
            let regs = unsafe { &(*uctx).uc_mcontext.gregs };
            let rip = regs[libc::REG_RIP as usize] as u64;
            let dump = format!(
                "[xur-stub]   rdi=0x{:x} rsi=0x{:x} rdx=0x{:x} rcx=0x{:x}\n\
                 [xur-stub]   r8=0x{:x} r9=0x{:x} rax=0x{:x} rbx=0x{:x}\n\
                 [xur-stub]   rsp=0x{:x} rbp=0x{:x}\n",
                regs[libc::REG_RDI as usize] as u64,
                regs[libc::REG_RSI as usize] as u64,
                regs[libc::REG_RDX as usize] as u64,
                regs[libc::REG_RCX as usize] as u64,
                regs[libc::REG_R8 as usize] as u64,
                regs[libc::REG_R9 as usize] as u64,
                regs[libc::REG_RAX as usize] as u64,
                regs[libc::REG_RBX as usize] as u64,
                regs[libc::REG_RSP as usize] as u64,
                regs[libc::REG_RBP as usize] as u64,
            );
            (rip, dump)
        }
    };
    #[cfg(not(target_os = "linux"))]
    let (rip, reg_dump) = (0u64, String::new());

    let mut msg = format!(
        "\n[xur-stub] CRASH: {} at rip=0x{:x} fault_addr=0x{:x}\n",
        sig_name, rip, fault_addr,
    );
    msg.push_str(&reg_dump);

    if rip != 0
        && let Ok(handle) = procodile::ProcessHandle::open_current()
    {
        let addr: procodile::Address = (rip as usize).into();
        if let Ok(Some(region)) = handle.region_at(addr) {
            let path = region
                .path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<anonymous>".into());
            let base: usize = region.base.into();
            let offset = rip - base as u64;
            msg.push_str(&format!(
                "[xur-stub]   module: {} base=0x{:x} rip_offset=0x{:x}\n",
                path, base, offset,
            ));
        } else {
            msg.push_str("[xur-stub]   rip not in any mapped region (JIT code?)\n");
        }
    }

    // Walk the faulting thread's stack. In a SIGABRT handler the live stack is
    // abort -> raise -> <this handler>, so the frames below the handler are the
    // code that called abort() (the CLR's fatal path, a native assert, etc.).
    // The DWARF unwinder crosses the signal frame, so this reveals the real
    // culprit the register dump alone can't. Built with debuginfo, our own and
    // hao's frames resolve to name+file; stripped system libs show as addresses
    // that the module/base line above lets us map with addr2line.
    msg.push_str("[xur-stub]   --- backtrace (faulting thread) ---\n");
    let bt = std::backtrace::Backtrace::force_capture();
    for line in format!("{bt}").lines() {
        msg.push_str("[xur-stub]   ");
        msg.push_str(line);
        msg.push('\n');
    }

    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(LOG_PATH)
        .and_then(|mut f| f.write_all(msg.as_bytes()));
    unsafe {
        let _ = libc::write(2, msg.as_ptr() as *const _, msg.len());
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

#[cfg(not(unix))]
pub(crate) fn install_crash_handler() {}
