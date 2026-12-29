//! What a native function can ask of the running program.

use xur_resolve::{DefId, RtType};

use crate::convert::ConvertCx;
use crate::layout::Layout;
use crate::{AdtInfo, RunResult, RuntimeError, ScriptThread, Value};

/// What a native function can ask of the running program.
pub trait Context: ConvertCx {
    /// Loads the module at `path`, relative to the file of the module
    /// making the call, and returns it as a value.
    fn import(&mut self, path: &str) -> RunResult<Value>;
    /// Formats `value` as `{}` does in format strings.
    fn display(&self, value: &Value) -> String;
    // `type_args` is inherited from `ConvertCx` (so `FromArg` conversions, which
    // only see `&dyn ConvertCx`, can read a turbofish too).
    /// Writes `text` to the program's standard output.
    fn print(&mut self, text: &str) -> RunResult<()>;
    /// Writes `text` to the program's standard error. By default this is the
    /// process's stderr; embedders can redirect it.
    fn eprint(&mut self, text: &str) -> RunResult<()> {
        use std::io::Write;
        std::io::stderr()
            .write_all(text.as_bytes())
            .map_err(|error| RuntimeError::new(format!("couldn't write to stderr: {error}")))
    }
    /// Calls a function, closure or constructor value.
    fn call(&mut self, callee: &Value, args: &[Value]) -> RunResult<Value>;
    /// Calls `f`, a function or closure taking no arguments, on a new
    /// thread; joining the thread gives its result. An error the thread ends
    /// in, or an `Err` that `f` returns, is reported by the engine if the
    /// thread is dropped without a join.
    fn spawn(&mut self, f: Value) -> RunResult<ScriptThread>;

    // Reflection, for `std::reflect`.

    /// How the type of `value` is named in messages, e.g. `` `Point` ``.
    fn describe_type(&self, value: &Value) -> String;
    /// `item`, about to go into `list`, as the list holds it: a typed list
    /// takes only items of its type (an integer that fits converts), and an
    /// empty list of a type still to be decided takes the type of the first
    /// item it gets. Without a VM to check by, any item goes in.
    fn admit(
        &self,
        list: &std::sync::Arc<std::sync::Mutex<crate::ListData>>,
        item: Value,
    ) -> RunResult<Value> {
        let _ = list;
        Ok(item)
    }
    /// The runtime type of `value` as a type value, preserving int/float width
    /// (`reflect::type_of`).
    fn type_of(&self, value: &Value) -> RtType;
    /// The struct or enum variant `def`, or `None` if it is neither.
    fn adt_info(&self, def: DefId) -> Option<AdtInfo>;
    /// How the struct or enum variant `def` is laid out in memory. An engine
    /// works each one out once, by [`Layout::of_struct`]. Fails if `def` is
    /// neither, or its attributes make no sense, and by default always.
    fn struct_layout(&self, _def: DefId) -> RunResult<Layout> {
        Err(RuntimeError::new(
            "only structs and enum variants have layouts",
        ))
    }
    /// The names of the methods `value.name()` can call.
    fn methods(&self, value: &Value) -> Vec<String>;
    /// `value.name`.
    fn field(&mut self, value: &Value, name: &str) -> RunResult<Value>;
    /// A copy of the struct `value` with the field `name` set to `new`.
    fn set_field(&mut self, value: &Value, name: &str, new: Value) -> RunResult<Value>;
    /// `receiver.name(args)`.
    fn call_method(&mut self, receiver: Value, name: &str, args: &[Value]) -> RunResult<Value>;

    /// Attempts to coerce `value` into the struct or enum `target`, as
    /// `value as Type` does. Returns the coerced value, or an error if the
    /// coercion fails.
    fn try_cast(&self, value: &Value, target: DefId) -> RunResult<Value>;

    /// Reflection data for a function, closure, or constructor value.
    fn fn_info(&self, value: &Value) -> Option<crate::FnInfo>;

    /// The functions `def` calls, read from its lowered bytecode: its static
    /// call graph, in body order (see [`FnCall`](crate::FnCall)). `def` is a
    /// handle from [`FnInfo::def`](crate::FnInfo::def). The default is empty,
    /// for an engine that keeps no bytecode.
    fn fn_callees(&self, _def: DefId) -> Vec<crate::FnCall> {
        Vec::new()
    }

    /// Whether this engine has a working JIT compiler scripts can drive (see
    /// [`std::jit`](../jit)). The default is `false`, for an engine with none.
    fn jit_available(&self) -> bool {
        false
    }

    /// The JIT's verdict on `def` and the functions it reaches by direct call,
    /// `def` first: whether each would compile to native code and, if not, why
    /// (see [`JitVerdict`](crate::JitVerdict)). `def` is a handle from
    /// [`FnInfo::def`](crate::FnInfo::def). The default is empty.
    fn jit_explain(&self, _def: DefId) -> Vec<crate::JitVerdict> {
        Vec::new()
    }

    /// Force-compiles `def` to native code now, returning whether it then has
    /// native code (rather than staying interpreted). `def` is a handle from
    /// [`FnInfo::def`](crate::FnInfo::def). The default is `false`.
    fn jit_compile(&self, _def: DefId) -> bool {
        false
    }

    /// Emits `def` as a standalone, position-independent code blob with a
    /// natural C ABI (see [`StandaloneCode`](crate::StandaloneCode)), or `Err`
    /// with why it isn't a pure scalar kernel. `def` is a handle from
    /// [`FnInfo::def`](crate::FnInfo::def). The default reports no JIT.
    fn jit_emit_standalone(&self, _def: DefId) -> Result<crate::StandaloneCode, String> {
        Err("this engine has no JIT".to_owned())
    }

    /// An opaque handle for calling xur closures from outside the normal
    /// execution path, such as from native hook callbacks. Returns `None`
    /// if the engine doesn't support it.
    fn shared_handle(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        None
    }

    /// The name of a definition: the variant name for an enum variant,
    /// the type name for a struct or enum.
    fn def_name(&self, _def: DefId) -> Option<String> {
        None
    }

    /// The variants of the enum `def`: `(name, variant_def, has_fields)`.
    fn enum_variants(&self, _def: DefId) -> Vec<(String, DefId, bool)> {
        Vec::new()
    }
}
