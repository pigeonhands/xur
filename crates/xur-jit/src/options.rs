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
}

impl Default for JitOptions {
    fn default() -> Self {
        Self {
            opt_level: OptLevel::default(),
            verify: cfg!(debug_assertions),
            max_group_size: 64,
        }
    }
}
