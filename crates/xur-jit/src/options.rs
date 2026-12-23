//! How a [`Jit`](crate::Jit) compiles.

/// How much work the code generator puts into the code it makes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OptLevel {
    /// No optimisation: the fastest to compile, the slowest to run.
    None,
    /// Optimise for running time.
    #[default]
    Speed,
    /// Optimise for running time, preferring smaller code where both do.
    SpeedAndSize,
}

impl OptLevel {
    /// The value of the code generator's `opt_level` setting.
    pub(crate) fn setting(self) -> &'static str {
        match self {
            OptLevel::None => "none",
            OptLevel::Speed => "speed",
            OptLevel::SpeedAndSize => "speed_and_size",
        }
    }
}

/// The settings of a [`Jit`](crate::Jit), for
/// [`Jit::with_options`](crate::Jit::with_options).
///
/// ```
/// use xur_jit::{JitOptions, OptLevel};
///
/// let mut options = JitOptions::default();
/// options.opt_level = OptLevel::None;
/// assert!(options.max_group_size > 0);
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct JitOptions {
    /// How much the generated code is optimised.
    pub opt_level: OptLevel,
    /// Whether the code generator checks the code it is handed before
    /// compiling it. A check that fails is a fault of this crate, not of a
    /// program, so it is on only in debug builds unless asked for.
    pub verify: bool,
    /// The most functions compiled together as one group (a function and
    /// those it reaches through direct calls). A callee past the limit is
    /// left out and called through the VM.
    pub max_group_size: usize,
    /// Where compiled code finds the call depth and the stop request in the
    /// interpreter it runs under, to count a call in and out, and poll for a
    /// stop, without calling a helper. `None` has it call
    /// [`Helper::Enter`](crate::Helper::Enter),
    /// [`Helper::Exit`](crate::Helper::Exit) and
    /// [`Helper::InterruptFlag`](crate::Helper::InterruptFlag) instead.
    pub interp_layout: Option<InterpLayout>,
}

/// Where three fields are in the VM's interpreter (the `interp` a
/// [`JitEntry`](crate::JitEntry) is called with), as offsets in bytes from
/// its address. The fields are the ones [`Helper::Enter`](crate::Helper::Enter)
/// and [`Helper::Exit`](crate::Helper::Exit) work on: compiled code given
/// their places reads and writes them itself, and calls `Enter` only to
/// raise the error of a call nested too deep or of a program asked to stop.
///
/// ```
/// use xur_jit::{InterpLayout, JitOptions};
///
/// struct Interp {
///     depth: usize,
///     max_depth: usize,
///     stop_requested: &'static std::sync::atomic::AtomicBool,
/// }
///
/// let mut options = JitOptions::default();
/// options.interp_layout = Some(InterpLayout {
///     depth_offset: std::mem::offset_of!(Interp, depth) as u32,
///     max_depth_offset: std::mem::offset_of!(Interp, max_depth) as u32,
///     interrupt_flag_offset: std::mem::offset_of!(Interp, stop_requested) as u32,
/// });
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InterpLayout {
    /// The `usize` count of the calls running.
    pub depth_offset: u32,
    /// The `usize` count of calls that may run at once: a call made at that
    /// depth raises.
    pub max_depth_offset: u32,
    /// A pointer to the byte that is non-zero once the program has been
    /// asked to stop (what [`Helper::InterruptFlag`](crate::Helper::InterruptFlag)
    /// returns).
    pub interrupt_flag_offset: u32,
}

impl Default for JitOptions {
    fn default() -> Self {
        Self {
            opt_level: OptLevel::default(),
            verify: cfg!(debug_assertions),
            max_group_size: 64,
            interp_layout: None,
        }
    }
}
