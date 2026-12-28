//! Logs a fatal signal (registers, faulting module) and then hands it to
//! whatever handled it before the stub was loaded.
//!
//! The host's runtime may rely on these signals itself (a managed runtime
//! turns a `SIGSEGV` in managed code into a null-reference exception), so
//! the handler never ends the signal's story: once it has written its
//! report it calls the handler that was installed before it, or restores
//! the default action and raises the signal again.
//!
//! Everything the handler does is async-signal-safe: it formats into a
//! buffer set aside for it and uses only `open`, `read`, `write`, `close`,
//! `sigaction` and `raise`. It takes no lock and allocates nothing, so it
//! is safe to run on a thread that faulted while holding the allocator's or
//! the loader's lock. That rules out a symbolised backtrace; the report
//! gives the faulting module and the offset in it instead, for `addr2line`.
//!
//! It runs on the thread's signal stack, which may be as small as 8 KiB, of
//! which the kernel takes about 3.5 KiB to save the registers of a
//! processor with AVX-512. So its buffers are not on that stack.

#[cfg(unix)]
pub(crate) use unix::install_crash_handler;

/// There is no crash report where there are no Unix signals.
#[cfg(not(unix))]
pub(crate) fn install_crash_handler() {}

/// A fixed-size text buffer that formats without allocating. Text past its
/// capacity is dropped.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) struct FixedText<const CAPACITY: usize> {
    bytes: [u8; CAPACITY],
    length: usize,
}

#[cfg_attr(not(unix), allow(dead_code))]
impl<const CAPACITY: usize> FixedText<CAPACITY> {
    pub(crate) const fn new() -> Self {
        Self {
            bytes: [0; CAPACITY],
            length: 0,
        }
    }

    fn clear(&mut self) {
        self.length = 0;
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }

    pub(crate) fn push_bytes(&mut self, text: &[u8]) {
        let room = CAPACITY - self.length;
        let taken = text.len().min(room);
        self.bytes[self.length..self.length + taken].copy_from_slice(&text[..taken]);
        self.length += taken;
    }

    pub(crate) fn push_str(&mut self, text: &str) {
        self.push_bytes(text.as_bytes());
    }

    /// Appends `value` as `0x` and its hexadecimal digits, without leading
    /// zeros.
    pub(crate) fn push_hex(&mut self, value: u64) {
        let mut digits = [0u8; 16];
        let mut count = 0;
        let mut rest = value;
        loop {
            digits[count] = b"0123456789abcdef"[(rest & 0xf) as usize];
            count += 1;
            rest >>= 4;
            if rest == 0 {
                break;
            }
        }
        self.push_str("0x");
        for digit in digits[..count].iter().rev() {
            self.push_bytes(std::slice::from_ref(digit));
        }
    }
}

/// One mapping of the process, from a line of `/proc/self/maps`.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct Mapping<'a> {
    pub(crate) start: u64,
    pub(crate) end: u64,
    /// The mapping's offset into its file.
    pub(crate) file_offset: u64,
    /// The mapped file's path; empty for an anonymous mapping.
    pub(crate) path: &'a [u8],
}

/// Parses a line of `/proc/self/maps`
/// (`start-end perms offset dev inode  path`), without allocating.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_maps_line(line: &[u8]) -> Option<Mapping<'_>> {
    fn hex(text: &[u8]) -> Option<u64> {
        if text.is_empty() || text.len() > 16 {
            return None;
        }
        text.iter().try_fold(0u64, |value, &digit| {
            let digit = match digit {
                b'0'..=b'9' => digit - b'0',
                b'a'..=b'f' => digit - b'a' + 10,
                b'A'..=b'F' => digit - b'A' + 10,
                _ => return None,
            };
            Some(value << 4 | u64::from(digit))
        })
    }
    let mut fields = line.split(|&byte| byte == b' ').filter(|f| !f.is_empty());
    let range = fields.next()?;
    let dash = range.iter().position(|&byte| byte == b'-')?;
    let start = hex(&range[..dash])?;
    let end = hex(&range[dash + 1..])?;
    let _permissions = fields.next()?;
    let file_offset = hex(fields.next()?)?;
    let _device = fields.next()?;
    let inode = fields.next()?;
    // The path is the rest of the line (it may hold spaces): it starts at
    // the first byte after the inode that is not a space.
    let after_inode = inode.as_ptr() as usize - line.as_ptr() as usize + inode.len();
    let path_start = line[after_inode..]
        .iter()
        .position(|&byte| byte != b' ')
        .map_or(line.len(), |skipped| after_inode + skipped);
    Some(Mapping {
        start,
        end,
        file_offset,
        path: &line[path_start..],
    })
}

#[cfg(unix)]
mod unix {
    use std::cell::UnsafeCell;
    use std::mem::MaybeUninit;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

    use super::FixedText;

    /// The signals a crash is reported for.
    const CRASH_SIGNALS: [libc::c_int; 3] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGABRT];

    /// The file descriptor the report is appended to besides stderr, or -1.
    static LOG_FD: AtomicI32 = AtomicI32::new(-1);

    /// What handled one signal before the stub's handler was installed.
    struct Previous {
        /// The signal; 0 while the slot is free, -1 while it is being set.
        signal: AtomicI32,
        action: UnsafeCell<MaybeUninit<libc::sigaction>>,
    }

    // SAFETY: `action` is written once, before `signal` is set and before
    // the handler that reads it is installed; after that it is only read.
    unsafe impl Sync for Previous {}

    impl Previous {
        const fn free() -> Self {
            Self {
                signal: AtomicI32::new(0),
                action: UnsafeCell::new(MaybeUninit::uninit()),
            }
        }
    }

    /// One slot per signal a handler was installed for: the crash signals,
    /// and those the tests use.
    static PREVIOUS: [Previous; CRASH_SIGNALS.len() + if cfg!(test) { 2 } else { 0 }] =
        [const { Previous::free() }; _];

    /// What a report is made in.
    struct ReportBuffers {
        text: FixedText<2048>,
        /// The bytes read of `/proc/self/maps` that are not yet parsed.
        maps: [u8; 1024],
    }

    /// Buffers for one report at a time.
    struct ReportSlot {
        taken: AtomicBool,
        buffers: UnsafeCell<ReportBuffers>,
    }

    // SAFETY: `buffers` is only used by the handler that set `taken`.
    unsafe impl Sync for ReportSlot {}

    /// Enough for a few threads to fault at once, or for a fault while
    /// reporting one.
    static REPORT_SLOTS: [ReportSlot; 4] = [const {
        ReportSlot {
            taken: AtomicBool::new(false),
            buffers: UnsafeCell::new(ReportBuffers {
                text: FixedText::new(),
                maps: [0; 1024],
            }),
        }
    }; 4];

    /// Runs `make_report` with a free slot's buffers, the text empty; `false`
    /// if every slot is taken.
    fn with_report_buffers(make_report: impl FnOnce(&mut ReportBuffers)) -> bool {
        let Some(slot) = REPORT_SLOTS
            .iter()
            .find(|slot| !slot.taken.swap(true, Ordering::Acquire))
        else {
            return false;
        };
        // SAFETY: the slot was free and is marked taken until the end.
        let buffers = unsafe { &mut *slot.buffers.get() };
        buffers.text.clear();
        make_report(buffers);
        slot.taken.store(false, Ordering::Release);
        true
    }

    /// What handled `signal` before the stub's handler.
    fn previous_action(signal: libc::c_int) -> Option<libc::sigaction> {
        PREVIOUS
            .iter()
            .find(|slot| slot.signal.load(Ordering::Acquire) == signal)
            // SAFETY: a slot's action was written before its signal was set.
            .map(|slot| unsafe { (*slot.action.get()).assume_init() })
    }

    /// Installs the crash handler for the crash signals, once, keeping what
    /// handled each before so the handler can pass the signal on.
    pub(crate) fn install_crash_handler() {
        static INSTALLED: AtomicBool = AtomicBool::new(false);
        if INSTALLED.swap(true, Ordering::AcqRel) {
            return;
        }
        if crate::LOG_FILE.is_on() {
            // SAFETY: the path is a NUL-terminated string.
            let log = unsafe {
                libc::open(
                    crate::LOG_FILE_PATH_C.as_ptr(),
                    libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_CLOEXEC,
                    0o644,
                )
            };
            LOG_FD.store(log, Ordering::Release);
        }
        for signal in CRASH_SIGNALS {
            install_for(signal);
        }
    }

    /// Installs the handler for `signal`, saving the previous disposition
    /// first. Does nothing if no slot is free or the signal can't be read.
    pub(super) fn install_for(signal: libc::c_int) -> bool {
        let Some(slot) = PREVIOUS.iter().find(|slot| {
            slot.signal
                .compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        }) else {
            return false;
        };
        // SAFETY: `sigaction` with a null new action only reads the current
        // one into the slot, which nothing else touches while its signal is
        // -1; the new action is fully initialised before it is installed,
        // and its handler is an `extern "C"` function of the `SA_SIGINFO`
        // signature.
        unsafe {
            if libc::sigaction(signal, std::ptr::null(), (*slot.action.get()).as_mut_ptr()) != 0 {
                slot.signal.store(0, Ordering::Release);
                return false;
            }
            slot.signal.store(signal, Ordering::Release);
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = crash_signal_handler as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut()) == 0
        }
    }

    /// Writes all of `text` to `fd`, as far as it goes.
    fn write_all(fd: libc::c_int, mut text: &[u8]) {
        while !text.is_empty() {
            // SAFETY: `text` is readable for its length.
            let written = unsafe { libc::write(fd, text.as_ptr().cast(), text.len()) };
            if written <= 0 {
                return;
            }
            text = &text[written as usize..];
        }
    }

    /// Writes `text` to stderr and to the log file.
    fn report(text: &[u8]) {
        write_all(2, text);
        let log = LOG_FD.load(Ordering::Acquire);
        if log >= 0 {
            write_all(log, text);
        }
    }

    /// Appends the argument and frame registers to `text`; gives the
    /// faulting instruction's address.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn push_registers<const N: usize>(text: &mut FixedText<N>, context: *mut libc::c_void) -> u64 {
        if context.is_null() {
            return 0;
        }
        // SAFETY: the kernel passes an `SA_SIGINFO` handler a valid
        // `ucontext_t` as its third argument.
        let registers = unsafe { &(*context.cast::<libc::ucontext_t>()).uc_mcontext.gregs };
        let named = [
            ("rdi", libc::REG_RDI),
            ("rsi", libc::REG_RSI),
            ("rdx", libc::REG_RDX),
            ("rcx", libc::REG_RCX),
            ("r8", libc::REG_R8),
            ("r9", libc::REG_R9),
            ("rax", libc::REG_RAX),
            ("rbx", libc::REG_RBX),
            ("rsp", libc::REG_RSP),
            ("rbp", libc::REG_RBP),
        ];
        for (index, (name, register)) in named.iter().enumerate() {
            text.push_str(if index % 4 == 0 { "[xur-stub]   " } else { " " });
            text.push_str(name);
            text.push_str("=");
            text.push_hex(registers[*register as usize] as u64);
            if index % 4 == 3 || index == named.len() - 1 {
                text.push_str("\n");
            }
        }
        registers[libc::REG_RIP as usize] as u64
    }

    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    fn push_registers<const N: usize>(
        _text: &mut FixedText<N>,
        _context: *mut libc::c_void,
    ) -> u64 {
        0
    }

    /// Appends the module `address` is in, its base and the address's
    /// offset in the module's file, read from `/proc/self/maps` with raw
    /// system calls, `line` being where it is read to.
    #[cfg(target_os = "linux")]
    fn push_module<const N: usize>(text: &mut FixedText<N>, line: &mut [u8], address: u64) {
        // SAFETY: the path is a NUL-terminated string.
        let maps = unsafe { libc::open(c"/proc/self/maps".as_ptr(), libc::O_RDONLY) };
        if maps < 0 {
            return;
        }
        // One line at a time: `line` holds the bytes read that are not yet
        // parsed. A line longer than the buffer is skipped.
        let mut held = 0usize;
        let mut skipping = false;
        let mut found = false;
        'read: loop {
            // SAFETY: the buffer is writable from `held` to its end.
            let read =
                unsafe { libc::read(maps, line[held..].as_mut_ptr().cast(), line.len() - held) };
            if read <= 0 {
                break;
            }
            held += read as usize;
            let mut start = 0;
            while let Some(length) = line[start..held].iter().position(|&byte| byte == b'\n') {
                let current = &line[start..start + length];
                start += length + 1;
                if std::mem::take(&mut skipping) {
                    continue;
                }
                let Some(mapping) = super::parse_maps_line(current) else {
                    continue;
                };
                if (mapping.start..mapping.end).contains(&address) {
                    text.push_str("[xur-stub]   module: ");
                    if mapping.path.is_empty() {
                        text.push_str("<anonymous>");
                    } else {
                        text.push_bytes(mapping.path);
                    }
                    text.push_str(" base=");
                    text.push_hex(mapping.start);
                    text.push_str(" file_offset=");
                    text.push_hex(address - mapping.start + mapping.file_offset);
                    text.push_str("\n");
                    found = true;
                    break 'read;
                }
            }
            if start == 0 && held == line.len() {
                // No line end in a full buffer: drop it and the line's rest.
                held = 0;
                skipping = true;
            } else {
                line.copy_within(start..held, 0);
                held -= start;
            }
        }
        // SAFETY: `maps` is the descriptor opened above.
        unsafe { libc::close(maps) };
        if !found {
            text.push_str("[xur-stub]   rip not in any mapped region (JIT code?)\n");
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn push_module<const N: usize>(_text: &mut FixedText<N>, _line: &mut [u8], _address: u64) {}

    /// Writes the report of a signal the kernel gave the handler.
    #[inline(never)]
    fn report_signal(
        buffers: &mut ReportBuffers,
        signal: libc::c_int,
        info: *mut libc::siginfo_t,
        context: *mut libc::c_void,
        passes_on: bool,
    ) {
        let ReportBuffers { text, maps } = buffers;
        text.push_str("\n[xur-stub] ");
        if !passes_on {
            text.push_str("CRASH: ");
        }
        text.push_str(match signal {
            libc::SIGSEGV => "SIGSEGV",
            libc::SIGBUS => "SIGBUS",
            libc::SIGABRT => "SIGABRT",
            _ => "SIGNAL",
        });
        let fault_address = if info.is_null() {
            0
        } else {
            // SAFETY: the kernel passes a valid `siginfo_t`.
            unsafe { (*info).si_addr() as u64 }
        };
        text.push_str(" fault_addr=");
        text.push_hex(fault_address);
        if passes_on {
            text.push_str(" (passed to the handler installed before the stub)");
        }
        text.push_str("\n");
        let instruction = push_registers(text, context);
        if instruction != 0 {
            text.push_str("[xur-stub]   rip=");
            text.push_hex(instruction);
            text.push_str("\n");
            push_module(text, maps, instruction);
        }
        #[cfg(feature = "hooking")]
        {
            use crate::stub::native_hook::original_under_hook;
            if original_under_hook::is_running_on_this_thread() {
                text.push_str(original_under_hook::CRASH_NOTE);
            }
        }
        report(text.as_bytes());
    }

    /// Reports the signal, then passes it to what handled it before: the
    /// previous handler if there was one, the default action otherwise.
    ///
    /// # Safety
    /// Only for the kernel to call, as an `SA_SIGINFO` signal handler.
    unsafe extern "C" fn crash_signal_handler(
        signal: libc::c_int,
        info: *mut libc::siginfo_t,
        context: *mut libc::c_void,
    ) {
        let previous = previous_action(signal);
        let handler = previous.map_or(libc::SIG_DFL, |action| action.sa_sigaction);
        let passes_on = handler != libc::SIG_DFL && handler != libc::SIG_IGN;

        // Done with its buffers and its stack before the signal is passed on:
        // the handler that gets it runs on what is left of the same stack.
        if !with_report_buffers(|buffers| report_signal(buffers, signal, info, context, passes_on))
        {
            report(b"\n[xur-stub] one more signal, while others are being reported\n");
        }

        match previous {
            Some(action) if passes_on => {
                // SAFETY: `handler` is the function the process had
                // installed for this signal, of the signature its flags
                // say, called as the kernel would have called it.
                unsafe {
                    if action.sa_flags & libc::SA_SIGINFO != 0 {
                        let handler: unsafe extern "C" fn(
                            libc::c_int,
                            *mut libc::siginfo_t,
                            *mut libc::c_void,
                        ) = std::mem::transmute(handler);
                        handler(signal, info, context);
                    } else {
                        let handler: unsafe extern "C" fn(libc::c_int) =
                            std::mem::transmute(handler);
                        handler(signal);
                    }
                }
            }
            Some(action) if handler == libc::SIG_IGN => {
                // Ignored before: put that back and carry on.
                // SAFETY: `action` is the disposition read at install.
                unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) };
            }
            Some(_) | None => {
                // The default action: restore it and raise the signal
                // again, which is delivered when this handler returns.
                // SAFETY: a zeroed `sigaction` with `SIG_DFL` is the
                // default disposition.
                unsafe {
                    let mut default: libc::sigaction = std::mem::zeroed();
                    default.sa_sigaction = libc::SIG_DFL;
                    libc::sigaction(signal, &default, std::ptr::null_mut());
                    libc::raise(signal);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::AtomicUsize;

        static EARLIER_HANDLER_RUNS: AtomicUsize = AtomicUsize::new(0);

        extern "C" fn earlier_handler(_signal: libc::c_int) {
            EARLIER_HANDLER_RUNS.fetch_add(1, Ordering::Relaxed);
        }

        #[test]
        fn a_handler_installed_before_the_stub_still_gets_the_signal() {
            // A signal nothing else in the tests uses stands in for a
            // runtime's own fault handling.
            let signal = libc::SIGUSR2;
            // SAFETY: installs an `extern "C"` handler of the plain
            // signature for a signal the test owns, then raises it on this
            // thread.
            unsafe {
                let mut earlier: libc::sigaction = std::mem::zeroed();
                earlier.sa_sigaction = earlier_handler as *const () as usize;
                libc::sigemptyset(&mut earlier.sa_mask);
                assert_eq!(libc::sigaction(signal, &earlier, std::ptr::null_mut()), 0);
            }
            assert!(install_for(signal));
            // SAFETY: as above.
            unsafe { libc::raise(signal) };
            assert_eq!(EARLIER_HANDLER_RUNS.load(Ordering::Relaxed), 1);
            // The stub's handler stays installed, and keeps passing it on.
            // SAFETY: as above.
            unsafe { libc::raise(signal) };
            assert_eq!(EARLIER_HANDLER_RUNS.load(Ordering::Relaxed), 2);
        }

        extern "C" fn does_nothing(_signal: libc::c_int) {}

        /// The bytes of its signal stack a thread uses to handle `signal`.
        fn signal_stack_used(signal: libc::c_int) -> usize {
            const UNUSED: u8 = 0xA5;
            let handle = move || {
                let mut stack = vec![UNUSED; 256 * 1024];
                let ours = libc::stack_t {
                    ss_sp: stack.as_mut_ptr().cast(),
                    ss_flags: 0,
                    ss_size: stack.len(),
                };
                // SAFETY: `stack` outlives its use: the thread's own signal
                // stack is put back before it is read and dropped.
                unsafe {
                    let mut own: libc::stack_t = std::mem::zeroed();
                    assert_eq!(libc::sigaltstack(&ours, &mut own), 0);
                    libc::raise(signal);
                    assert_eq!(libc::sigaltstack(&own, std::ptr::null_mut()), 0);
                }
                stack.len() - stack.iter().position(|&byte| byte != UNUSED).unwrap()
            };
            std::thread::spawn(handle).join().unwrap()
        }

        #[test]
        fn the_handler_leaves_a_small_signal_stack_room() {
            // Signals nothing else in the tests uses.
            let (plain, reported) = (libc::SIGUSR1, libc::SIGWINCH);
            for signal in [plain, reported] {
                // SAFETY: installs an `extern "C"` handler of the plain
                // signature for a signal the test owns.
                unsafe {
                    let mut action: libc::sigaction = std::mem::zeroed();
                    action.sa_sigaction = does_nothing as *const () as usize;
                    action.sa_flags = libc::SA_ONSTACK;
                    libc::sigemptyset(&mut action.sa_mask);
                    assert_eq!(libc::sigaction(signal, &action, std::ptr::null_mut()), 0);
                }
            }
            assert!(install_for(reported));
            // What the kernel saves differs between processors, so it is
            // measured and left out. With AVX-512 it is about 3.5 KiB of a
            // stack of 8 KiB.
            let handler = signal_stack_used(reported) - signal_stack_used(plain);
            assert!(handler <= 3072, "the handler used {handler} bytes");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_formats_in_place_and_drops_what_does_not_fit() {
        let mut text = FixedText::<16>::new();
        text.push_str("rip=");
        text.push_hex(0x7f00_1234);
        assert_eq!(text.as_bytes(), b"rip=0x7f001234");
        text.push_hex(0);
        assert_eq!(text.as_bytes(), b"rip=0x7f0012340x");

        let mut widest = FixedText::<32>::new();
        widest.push_hex(u64::MAX);
        assert_eq!(widest.as_bytes(), b"0xffffffffffffffff");
    }

    #[test]
    fn a_maps_line_gives_the_mapping_and_its_path() {
        let line = b"7f1c2a400000-7f1c2a5d0000 r-xp 00028000 103:02 1234567   /usr/lib/lib c.so.6";
        assert_eq!(
            parse_maps_line(line),
            Some(Mapping {
                start: 0x7f1c_2a40_0000,
                end: 0x7f1c_2a5d_0000,
                file_offset: 0x28000,
                path: b"/usr/lib/lib c.so.6",
            })
        );
        let anonymous = b"7ffd1000-7ffd2000 rw-p 00000000 00:00 0";
        assert_eq!(parse_maps_line(anonymous).unwrap().path, b"");
        assert_eq!(parse_maps_line(b"not a mapping"), None);
    }
}
