//! A hook target found in a loaded module: where a byte pattern matches, or
//! a fixed distance from the module's base, moved on from there by offsets
//! and by following the operand of a `call`.

use std::ffi::CString;

/// Where the search for the target starts.
#[derive(Clone)]
enum Start {
    /// The one place the byte pattern matches in the module's code.
    Pattern(String),
    /// This many bytes from the module's base.
    Offset(usize),
}

/// One move of the target from where it is.
#[derive(Clone, Copy)]
enum Step {
    /// By this many bytes.
    Offset(isize),
    /// To where the `call` or `jmp` at the target goes: its opcode byte is
    /// skipped and its 32-bit relative operand followed.
    FollowCall,
}

/// A target in a module, resolved when a hook is made on it.
#[derive(Clone)]
pub(crate) struct Place {
    /// The module, `None` for the main program; or why its name is none.
    module: Option<Result<CString, String>>,
    module_name: String,
    start: Start,
    steps: Vec<Step>,
}

/// The most moves the hook builder takes for one target.
const MOST_MOVES: usize = 8;

impl Place {
    fn new(module: &str, start: Start) -> Self {
        Self {
            // A name no module has (one with a NUL in it) is found out when
            // the hook is made.
            module: (!module.is_empty()).then(|| CString::new(module).map_err(|e| e.to_string())),
            module_name: if module.is_empty() {
                "the main program".to_owned()
            } else {
                module.to_owned()
            },
            start,
            steps: Vec::new(),
        }
    }

    /// Where `pattern` matches in `module` (the main program for `""`).
    pub(crate) fn pattern(module: &str, pattern: &str) -> Self {
        Self::new(module, Start::Pattern(pattern.to_owned()))
    }

    /// `offset` bytes from the base of `module` (the main program for `""`).
    pub(crate) fn offset_in(module: &str, offset: usize) -> Self {
        Self::new(module, Start::Offset(offset))
    }

    /// This place, moved by `bytes`.
    pub(crate) fn offset(&self, bytes: isize) -> Self {
        self.moved(Step::Offset(bytes))
    }

    /// The place the `call` or `jmp` here goes to.
    pub(crate) fn follow_call(&self) -> Self {
        self.moved(Step::FollowCall)
    }

    fn moved(&self, step: Step) -> Self {
        let mut moved = self.clone();
        moved.steps.push(step);
        moved
    }

    /// The hook builder for this place, or why it takes none.
    pub(crate) fn builder(&self) -> Result<hooking::HookBuilder<'_, 'static>, String> {
        let moves: usize = self
            .steps
            .iter()
            .map(|step| match step {
                Step::Offset(_) => 1,
                Step::FollowCall => 2,
            })
            .sum();
        if moves > MOST_MOVES {
            return Err(format!(
                "{self}: too many moves (an offset is one and a followed call two, of at most {MOST_MOVES})"
            ));
        }
        let module = match &self.module {
            Some(Ok(module)) => Some(module.as_c_str()),
            Some(Err(why)) => return Err(self.name(why)),
            None => None,
        };
        let mut builder = match &self.start {
            Start::Pattern(pattern) => hooking::HookBuilder::pattern(module, pattern),
            Start::Offset(offset) => hooking::HookBuilder::at_offset(module, *offset),
        };
        for step in &self.steps {
            builder = match step {
                Step::Offset(bytes) => builder.offset(*bytes),
                Step::FollowCall => builder.offset(1).follow_rel32(),
            };
        }
        Ok(builder.with_writer(super::hook_writer()))
    }

    /// `why` a hook on this place failed, naming the place.
    pub(crate) fn name(&self, why: impl std::fmt::Display) -> String {
        format!("{self}: {why}")
    }
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.start {
            Start::Pattern(pattern) => write!(f, "pattern \"{pattern}\" in {}", self.module_name)?,
            Start::Offset(offset) => write!(f, "offset {offset:#x} in {}", self.module_name)?,
        }
        for step in &self.steps {
            match step {
                Step::Offset(bytes) => write!(f, ", moved by {bytes}")?,
                Step::FollowCall => write!(f, ", call followed")?,
            }
        }
        Ok(())
    }
}
