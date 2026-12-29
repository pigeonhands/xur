//! What native functions can ask of the interpreter.

use std::path::Path;
use std::sync::Arc;

use xur_bytecode::{Function, InstKind};
use xur_resolve::{DefId, LangItems};
use xur_runtime::convert::ConvertCx;
use xur_runtime::layout::Layout;
use xur_runtime::marshal::describe_error;
use xur_runtime::{
    AdtInfo, Context, FnCall, FnCallKind, FnInfo, JitVerdict, Registry, RunResult, RuntimeError,
    RuntimeErrorKind, ScriptThread, StandaloneCode, ThreadValue, TypeRef, UnjoinedErrorReport,
    Value, lock,
};
use xur_span::{Span, Symbol};

use crate::interp::Interp;

impl ConvertCx for Interp<'_> {
    fn lang(&self) -> &LangItems {
        &self.shared.lang
    }

    fn registry(&self) -> &Registry {
        &self.shared.registry
    }

    fn call_handle(&self) -> Option<std::sync::Arc<dyn xur_runtime::convert::CallHandle>> {
        let shared = std::sync::Arc::clone(self.shared);
        let handle: std::sync::Arc<dyn xur_runtime::convert::CallHandle> = shared;
        Some(handle)
    }

    fn type_args(&self) -> &[TypeRef] {
        &self.native_type_args
    }

    fn describe_span(&self, span: Span) -> String {
        self.shared.describe_span(span)
    }

    fn repr_value(&self, def: DefId) -> Option<i64> {
        self.shared.repr_value(def)
    }
}

impl Context for Interp<'_> {
    /// Loads a module at runtime. A relative path is relative to the file
    /// of the module whose code is running.
    fn import(&mut self, path: &str) -> RunResult<Value> {
        let path = {
            let program = self.shared.program();
            let dir = self
                .module
                .and_then(|module| program.krate.module(module).path.parent())
                .unwrap_or(Path::new(""))
                .to_owned();
            // A directory names its `lib.xur`, as the program's loader
            // sees directories.
            program.module_file(&dir.join(path))
        };
        self.shared.import(&path).map(Value::Module)
    }

    fn display(&self, value: &Value) -> String {
        self.display_value(value)
    }

    fn call(&mut self, callee: &Value, args: &[Value]) -> RunResult<Value> {
        self.call_value(callee, args, Vec::new(), Span::default())
    }

    /// Runs `f` on a new thread, with its own interpreter over the shared
    /// program. An error, or a returned `Err`, nothing joins it for goes to the VM's
    /// [`UnjoinedThreadErrors`](crate::thread_errors::UnjoinedThreadErrors).
    fn spawn(&mut self, f: Value) -> RunResult<ScriptThread> {
        let shared = Arc::clone(self.shared);
        let module = self.module;
        let run = move || {
            let mut interp = Interp::new(&shared);
            interp.module = module;
            let value = interp.call_value(&f, &[], Vec::new(), Span::default())?;
            let error = interp.returned_error(&value, str::to_owned);
            Ok(ThreadValue { value, error })
        };
        let shared = Arc::clone(self.shared);
        let prepare_report = move |error: &RuntimeError| -> Option<UnjoinedErrorReport> {
            // The program was stopped from outside, and this thread with it.
            if error.kind() == RuntimeErrorKind::Interrupted {
                return None;
            }
            // The report may be made as the program is torn down, so it
            // holds the text and not the program.
            let described = describe_error(&*shared, error);
            let errors = Arc::clone(&shared.unjoined_thread_errors);
            Some(Box::new(move || errors.report(&described)))
        };
        let thread = ScriptThread::start(crate::THREAD_STACK_SIZE, run, prepare_report)
            .map_err(|error| RuntimeError::new(format!("couldn't spawn a thread: {error}")))?;
        self.thread_started_at = Some(self.depth);
        Ok(thread)
    }

    fn print(&mut self, text: &str) -> RunResult<()> {
        lock(&self.shared.stdout)
            .write_all(text.as_bytes())
            .map_err(|error| RuntimeError::new(format!("couldn't write to stdout: {error}")))
    }

    fn eprint(&mut self, text: &str) -> RunResult<()> {
        lock(&self.shared.stderr)
            .write_all(text.as_bytes())
            .map_err(|error| RuntimeError::new(format!("couldn't write to stderr: {error}")))
    }

    fn describe_type(&self, value: &Value) -> String {
        Interp::describe_type(self, value)
    }

    fn admit(
        &self,
        list: &std::sync::Arc<std::sync::Mutex<xur_runtime::ListData>>,
        item: Value,
    ) -> RunResult<Value> {
        Interp::admit(self, list, item)
    }

    fn type_of(&self, value: &Value) -> xur_resolve::RtType {
        Interp::type_of(self, value)
    }

    fn adt_info(&self, def: DefId) -> Option<AdtInfo> {
        Interp::adt_info(self, def)
    }

    fn struct_layout(&self, def: DefId) -> RunResult<Layout> {
        Interp::struct_layout(self, def)
    }

    fn methods(&self, value: &Value) -> Vec<String> {
        self.methods_of(value)
    }

    fn field(&mut self, value: &Value, name: &str) -> RunResult<Value> {
        Interp::field(self, value, Symbol::intern(name))
    }

    fn set_field(&mut self, value: &Value, name: &str, new: Value) -> RunResult<Value> {
        Interp::set_field(self, value, Symbol::intern(name), new)
    }

    fn call_method(&mut self, receiver: Value, name: &str, args: &[Value]) -> RunResult<Value> {
        Interp::call_method(
            self,
            receiver,
            Symbol::intern(name),
            args,
            Vec::new(),
            Span::default(),
        )
    }

    fn try_cast(&self, value: &Value, target: DefId) -> RunResult<Value> {
        let program = self.shared.program();
        let name = program.resolutions().def_path(target);
        let ty = xur_bytecode::RtType::Adt {
            def: target,
            name,
            args: Vec::new(),
        };
        match self.check_type(value, &ty)? {
            Some(coerced) => Ok(coerced),
            None => Ok(value.clone()),
        }
    }

    fn shared_handle(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        Some(Box::new(crate::SharedHandle(Arc::clone(self.shared))))
    }

    fn def_name(&self, def: DefId) -> Option<String> {
        Some(
            self.shared
                .program()
                .resolutions()
                .definitions()
                .get(def)
                .name
                .to_string(),
        )
    }

    fn enum_variants(&self, def: DefId) -> Vec<(String, DefId, bool)> {
        use xur_resolve::{DefKind, Namespace, Res};
        let program = self.shared.program();
        let resolutions = program.resolutions();
        let mut variants: Vec<_> = resolutions
            .scope_entries(def, Namespace::Value)
            .into_iter()
            .filter_map(|(name, res)| match res {
                Res::Def(DefKind::Variant | DefKind::NativeVariant(_), vdef) => {
                    let has_fields = self
                        .adt_info(vdef)
                        .map(|info| !info.fields.is_empty())
                        .unwrap_or(false);
                    Some((name.to_string(), vdef, has_fields))
                }
                _ => None,
            })
            .collect();
        variants.sort_by_key(|(_, vdef, _)| *vdef);
        variants
    }

    fn fn_info(&self, value: &Value) -> Option<FnInfo> {
        match value {
            Value::Fn(def) => {
                let function = self.shared.code(*def).ok()?;
                Some(FnInfo {
                    name: function.name.clone(),
                    param_count: function.params as usize,
                    param_names: function
                        .param_names
                        .iter()
                        .map(|n| n.map(|s| s.to_string()))
                        .collect(),
                    param_types: function.param_types.clone(),
                    return_type: function.ret_type.clone(),
                    def: Some(*def),
                })
            }
            Value::Closure(closure) => {
                let function = Arc::clone(&closure.code).downcast::<Function>().ok()?;
                Some(FnInfo {
                    name: function.name.clone(),
                    param_count: function.params as usize,
                    param_names: function
                        .param_names
                        .iter()
                        .map(|n| n.map(|s| s.to_string()))
                        .collect(),
                    param_types: function.param_types.clone(),
                    return_type: function.ret_type.clone(),
                    // A closure has no `DefId`; its body is anonymous.
                    def: None,
                })
            }
            Value::NativeFn(id) => {
                let nf = self.shared.registry.function(*id);
                let param_count = nf.signature.as_ref().map_or(0, |s| s.params.len());
                Some(FnInfo {
                    name: nf.name.clone(),
                    param_count,
                    param_names: Vec::new(),
                    param_types: Vec::new(),
                    return_type: None,
                    // A native function has no xur bytecode to walk.
                    def: None,
                })
            }
            Value::Ctor(def) => {
                let info = Interp::adt_info(self, *def)?;
                Some(FnInfo {
                    name: info.name,
                    param_count: info.fields.len(),
                    param_names: info
                        .fields
                        .iter()
                        .map(|f| f.name.map(|s| s.to_string()))
                        .collect(),
                    param_types: Vec::new(),
                    return_type: None,
                    def: Some(*def),
                })
            }
            _ => None,
        }
    }

    fn fn_callees(&self, def: DefId) -> Vec<FnCall> {
        // No body to walk (a constructor, a definition without code) means no
        // call graph; report nothing rather than erroring.
        let Ok(function) = self.shared.code(def) else {
            return Vec::new();
        };
        let program = self.shared.program();
        let resolutions = program.resolutions();
        function
            .blocks
            .iter()
            .flat_map(|block| &block.insts)
            .filter_map(|inst| match &inst.kind {
                InstKind::CallStatic { def, .. } => Some(FnCall {
                    name: resolutions.def_path(*def),
                    def: Some(*def),
                    kind: FnCallKind::Direct,
                }),
                InstKind::MethodCall { method, .. } | InstKind::TyParamCall { method, .. } => {
                    Some(FnCall {
                        name: method.to_string(),
                        def: None,
                        kind: FnCallKind::Method,
                    })
                }
                InstKind::Call { .. } => Some(FnCall {
                    name: String::new(),
                    def: None,
                    kind: FnCallKind::Dynamic,
                }),
                _ => None,
            })
            .collect()
    }

    fn jit_available(&self) -> bool {
        #[cfg(feature = "jit")]
        {
            self.shared.jit_switches.never().is_none() && self.shared.jit.with(|_| ()).is_ok()
        }
        #[cfg(not(feature = "jit"))]
        {
            false
        }
    }

    fn jit_explain(&self, def: DefId) -> Vec<JitVerdict> {
        #[cfg(feature = "jit")]
        {
            // The JIT reports `def` and the functions it reaches by direct
            // call; the source lets it fetch their bodies as it discovers them.
            let source = crate::JitFns(self.shared);
            let Ok(verdicts) = self
                .shared
                .jit
                .with(|jit| jit.explain(def.as_u32(), &source))
            else {
                return Vec::new();
            };
            let program = self.shared.program();
            let resolutions = program.resolutions();
            verdicts
                .into_iter()
                .map(|(called, verdict)| {
                    let called = DefId::from_u32(called);
                    JitVerdict {
                        def: called,
                        name: resolutions.def_path(called),
                        compilable: verdict.is_ok(),
                        reason: verdict.err().map(|reject| reject.to_string()),
                    }
                })
                .collect()
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = def;
            Vec::new()
        }
    }

    fn jit_compile(&self, def: DefId) -> bool {
        #[cfg(feature = "jit")]
        {
            !self.shared.jit_switches.is_off() && self.shared.jit_compiled(def).is_some()
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = def;
            false
        }
    }

    fn jit_emit_standalone(&self, def: DefId) -> Result<StandaloneCode, String> {
        #[cfg(feature = "jit")]
        {
            let function = self.shared.code(def).map_err(|error| error.to_string())?;
            let source = crate::JitFns(self.shared);
            match self
                .shared
                .jit
                .with(|jit| jit.emit_standalone(&function, &source))?
            {
                Ok(code) => Ok(StandaloneCode {
                    bytes: code.bytes,
                    signature: code.signature,
                }),
                Err(reject) => Err(reject.to_string()),
            }
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = def;
            Err("this build of the VM has no JIT (the `jit` feature is off)".to_owned())
        }
    }
}
