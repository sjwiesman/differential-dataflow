//! Modules, their instances, and the host kernels that call them.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use corgi::{Builder, Graph, Handle, Heap, HostKernel, NumOp, Op, Shape};
use interactive::lambda::Function;
use wasmtime::{Config, Engine, ExternType, InstancePre, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc};

use crate::lanes::{Arg, Failed, Lanes, Out, Sink};
use crate::types::{self, Type};

/// The most rows one call passes: enough that the call costs nothing beside them, and few enough
/// that their lanes stay in cache and that finding a failed row is quick.
const ROWS: usize = 8192;

/// An idle instance keeps its memory, which never shrinks, only up to this many bytes.
const IDLE_BYTES: usize = 64 << 20;

/// What a program sees of a row that fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The function's result is `Option(T)`, and `None` for that row.
    None,
    /// The function's result is `T`, and the worker panics: for a function that cannot fail.
    Panic,
}

/// How a module's functions run.
#[derive(Clone, Debug)]
pub struct Options {
    pub failure: Failure,
    /// The most Cranelift fuel, about one unit per WebAssembly instruction, that a row may use.
    /// With `None` nothing is counted, and a row that loops forever holds its worker forever.
    pub fuel: Option<u64>,
    /// The most bytes of memory that a row may need.
    pub memory: usize,
}

impl Default for Options {
    fn default() -> Self { Options { failure: Failure::None, fuel: Some(100_000_000), memory: 256 << 20 } }
}

/// Compile `wasm`, a binary module, and give its functions, in the order it exports them.
pub fn load(wasm: &[u8], options: Options) -> Result<Vec<Function>, String> {
    let mut config = Config::new();
    config.consume_fuel(options.fuel.is_some());
    // The same bits on every machine. The other freedom WebAssembly gives an engine is which NaN an
    // operation returns, and `Out::read` settles that: settling it at every operation, as Cranelift
    // can, makes float arithmetic several times slower.
    config.relaxed_simd_deterministic(true);
    // Only a panic shows where a row failed.
    config.wasm_backtrace(options.failure == Failure::Panic);
    let engine = Engine::new(&config).map_err(text)?;
    let module = Module::new(&engine, wasm).map_err(text)?;
    if let Some(import) = module.imports().next() {
        return Err(format!("the module imports `{}.{}`, and a function may import nothing", import.module(), import.name()));
    }
    let names: Vec<String> = module.exports()
        .filter(|e| matches!(e.ty(), ExternType::Func(_)))
        .filter_map(|e| e.name().strip_prefix("ddir-type:").map(str::to_owned))
        .collect();
    if names.is_empty() { return Err("the module exports no `ddir-type:` function".into()); }
    let start = Linker::new(&engine).instantiate_pre(&module).map_err(text)?;
    let shared = Arc::new(Shared { start, names, options, idle: Mutex::new(Vec::new()) });

    let mut instance = shared.instantiate()?;
    let functions = shared.names.iter().enumerate().map(|(index, name)| {
        let mut kernel = || -> Result<Function, String> {
            let (args, result) = types::parse(&instance.type_text(name)?)?;
            let output = match shared.options.failure {
                Failure::None => Shape::Sum(vec![Shape::Unit, result.shape()]),
                Failure::Panic => result.shape(),
            };
            let mut some = Builder::default();
            let input = some.input();
            let injected = some.add(Op::Inject(1, vec![Some(Shape::Unit), None]), vec![input]);
            let some = some.finish(injected);
            Ok(Arc::new(Kernel { index, input: args.shape(), output, args, result, some, shared: Arc::clone(&shared) }))
        };
        kernel().map_err(|e| format!("`{name}`: {e}"))
    }).collect();
    shared.put(instance);
    functions
}

/// [`load`] a module and register its functions for programs parsed afterwards. Gives their
/// names. Registers all of them or none.
pub fn register(wasm: &[u8], options: Options) -> Result<Vec<String>, String> {
    let functions = load(wasm, options)?;
    let mut seen = HashSet::new();
    for f in &functions {
        interactive::lambda::check_name(f.name())?;
        if !seen.insert(f.name()) { return Err(format!("`{}` is exported twice", f.name())); }
    }
    let names = functions.iter().map(|f| f.name().to_owned()).collect();
    functions.into_iter().for_each(interactive::lambda::register);
    Ok(names)
}

/// An error and its causes, on one line.
fn text(e: wasmtime::Error) -> String { format!("{e:#}") }

/// A compiled module, and its instances that no call is using.
struct Shared { start: InstancePre<StoreLimits>, names: Vec<String>, options: Options, idle: Mutex<Vec<Instance>> }

impl Shared {
    fn instantiate(&self) -> Result<Instance, String> {
        let limits = StoreLimitsBuilder::new().memory_size(self.options.memory).build();
        let mut store = Store::new(self.start.module().engine(), limits);
        store.limiter(|store| store);
        self.refuel(&mut store);
        let instance = self.start.instantiate(&mut store).map_err(text)?;
        let memory = instance.get_memory(&mut store, "memory").ok_or("the module exports no `memory`")?;
        let calls = self.names.iter()
            .map(|name| instance.get_typed_func(&mut store, &format!("ddir:{name}")).map_err(|e| format!("`{name}`: {}", text(e))))
            .collect::<Result<_, _>>()?;
        let alloc = instance.get_typed_func(&mut store, "ddir:alloc").map_err(text)?;
        let reset = instance.get_typed_func(&mut store, "ddir:reset").map_err(text)?;
        Ok(Instance { instance, memory, alloc, reset, calls, store })
    }

    fn refuel(&self, store: &mut Store<StoreLimits>) {
        if let Some(fuel) = self.options.fuel { store.set_fuel(fuel).expect("fuel is configured"); }
    }

    /// An idle instance, and whether it is new.
    fn take(&self) -> (Instance, bool) {
        match self.idle.lock().unwrap().pop() {
            Some(instance) => (instance, false),
            None => (self.fresh(), true),
        }
    }

    /// Loading made an instance, so a failure to make another is the machine's.
    fn fresh(&self) -> Instance { self.instantiate().unwrap_or_else(|e| panic!("cannot instantiate a loaded module: {e}")) }

    fn put(&self, instance: Instance) {
        if instance.memory.data_size(&instance.store) <= IDLE_BYTES { self.idle.lock().unwrap().push(instance); }
    }
}

struct Instance {
    instance: wasmtime::Instance,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    reset: TypedFunc<(), ()>,
    calls: Vec<TypedFunc<(u32, u32), u32>>,
    store: Store<StoreLimits>,
}

impl Instance {
    /// What `ddir-type:NAME` says.
    fn type_text(&mut self, name: &str) -> Result<String, String> {
        let get = self.instance.get_typed_func::<(), u32>(&mut self.store, &format!("ddir-type:{name}")).map_err(text)?;
        let at = get.call(&mut self.store, ()).map_err(text)?;
        let bytes = Lanes::new(self.memory.data(&self.store), at).next(None, 1)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| "its type is not text".into())
    }
}

/// Lanes written into an instance, by address and length.
struct Call<'i> { instance: &'i mut Instance, lanes: Vec<(u32, u32)> }

impl Call<'_> {
    fn alloc(&mut self, bytes: usize, fill: impl FnOnce(&mut [u8]) -> Result<(), Failed>) -> Result<u32, Failed> {
        // No module can allocate this much, but one row may ask for it.
        let size = u32::try_from(bytes).map_err(|_| Failed::msg("more arguments than its memory can hold"))?;
        let Instance { alloc, store, memory, .. } = &mut *self.instance;
        let at = alloc.call(&mut *store, size)?;
        let room = memory.data_mut(store).get_mut(at as usize..).and_then(|m| m.get_mut(..bytes));
        fill(room.unwrap_or_else(|| panic!("a WebAssembly function's `ddir:alloc` gave {bytes} bytes at {at}, outside its memory")))?;
        Ok(at)
    }
}

impl Sink for Call<'_> {
    fn lane(&mut self, len: usize, width: usize, fill: impl FnOnce(&mut [u8]) -> Result<(), Failed>) -> Result<(), Failed> {
        let at = self.alloc(len * width, fill)?;
        self.lanes.push((at, len as u32));
        Ok(())
    }
}

/// One function of a module.
struct Kernel {
    index: usize,
    args: Type,
    result: Type,
    input: Shape,
    output: Shape,
    /// Wraps a column in `Some`. It writes no tags, as `Heap::sum_from_tags` would for each row.
    some: Graph<NumOp>,
    shared: Arc<Shared>,
}

impl Kernel {
    /// Call the function on one range of rows and append its results to `out`, which a failure
    /// leaves alone.
    fn call(&self, instance: &mut Instance, args: &Arg<'_>, rows: std::ops::Range<usize>, out: &mut Out) -> Result<(), Failed> {
        let n = rows.len();
        self.shared.refuel(&mut instance.store);
        instance.reset.call(&mut instance.store, ())?;
        let mut call = Call { instance, lanes: Vec::new() };
        args.write(rows, &mut call)?;
        let lanes = std::mem::take(&mut call.lanes);
        let table = call.alloc(8 * lanes.len(), |bytes| {
            let words = lanes.iter().flat_map(|&(at, len)| [at, len]);
            for (o, word) in bytes.chunks_exact_mut(4).zip(words) { o.copy_from_slice(&word.to_le_bytes()); }
            Ok(())
        })?;
        let Instance { calls, store, memory, .. } = instance;
        let mut at = calls[self.index].call(&mut *store, (n as u32, table))?;
        if at == 0 {
            // It did work that it keeps. The rows get the fuel they would have had if the work had
            // been done before, so whether they fail does not depend on who came first.
            self.shared.refuel(store);
            at = calls[self.index].call(&mut *store, (n as u32, table))?;
            assert!(at != 0, "WebAssembly function `{}` returned no result, twice", self.name());
        }
        // Not a failed row: nothing this function returns can be believed.
        out.read(n, &mut Lanes::new(memory.data(&*store), at))
            .unwrap_or_else(|e| panic!("WebAssembly function `{}` returned {e}", self.name()));
        Ok(())
    }
}

impl HostKernel for Kernel {
    fn name(&self) -> &str { &self.shared.names[self.index] }
    fn input(&self) -> &Shape { &self.input }
    fn output(&self) -> &Shape { &self.output }

    fn eval(&self, heap: &mut Heap<'_>, input: Handle) -> Handle {
        // A copy, at the widths corgi stores: it gives lanes, ends and tags to borrow by range.
        let input = corgi::publish(heap, input).expect("a column within corgi's limits");
        let args = Arg::new(input.root(), &self.args);
        let rows = input.len();
        let mut out = Out::new(&self.result, rows);
        // The rows that failed, in order.
        let mut failed = Vec::new();

        // Ranges yet to run, the first last.
        let mut todo: Vec<_> = (0..rows).step_by(ROWS).map(|a| a..rows.min(a + ROWS)).rev().collect();
        let (mut instance, mut fresh) = self.shared.take();
        while let Some(range) = todo.pop() {
            let result = self.call(&mut instance, &args, range.clone(), &mut out);
            let was_fresh = std::mem::replace(&mut fresh, false);
            let Err(error) = result else { continue };
            // What failed may have left the instance in any state. Another decides.
            (instance, fresh) = (self.shared.fresh(), true);
            if range.len() > 1 {
                let middle = range.start + range.len() / 2;
                todo.extend([middle..range.end, range.start..middle]);
            } else if !was_fresh {
                todo.push(range);
            } else if self.shared.options.failure == Failure::Panic {
                panic!("WebAssembly function `{}` failed on a row: {}", self.name(), text(error));
            } else {
                failed.push(range.start);
            }
        }
        self.shared.put(instance);

        let out = out.finish(heap);
        if self.shared.options.failure == Failure::Panic { return out; }
        if failed.is_empty() { return heap.eval(&self.some, out).unwrap(); }
        let mut variants = vec![1; rows];
        for &row in &failed { variants[row] = 0; }
        let none = heap.unit(failed.len());
        heap.sum_from_tags(variants, vec![none, out]).unwrap()
    }
}
