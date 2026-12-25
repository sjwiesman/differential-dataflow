//! Modules, their instances, and the host kernels that call them.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, Mutex};

use corgi::{Builder, Graph, Handle, Heap, HostKernel, NumOp, Op, Shape};
use interactive::lambda::Function;
use wasmtime::{Config, Engine, ExternType, InstancePre, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc};

use crate::lanes::{Arg, Failed, Lanes, Out, Sink};
use crate::types::{self, Signature, Type};

/// The most rows one call passes: enough that the call costs nothing beside them, and few enough
/// that their lanes stay in cache and that finding a failed row is quick.
const ROWS: usize = 8192;

/// An idle instance keeps its memory, which never shrinks, only up to this many bytes.
const IDLE_BYTES: usize = 64 << 20;

/// And only if it was prepared for no more literals than this, as it cannot forget one.
const IDLE_LITERALS: usize = 1024;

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
            let Signature { literals, args, result } = types::parse(&instance.type_text(name)?)?;
            if literals.is_some() != instance.functions[index].prepare.is_some() {
                return Err("`ddir-prepare:` is for a function that takes literals, `(..) -> (..) -> ..`".into());
            }
            let fields: Vec<Shape> = literals.iter().chain([&args]).flat_map(Type::fields).map(Type::shape).collect();
            let shape = if fields.is_empty() { Shape::Unit } else { Shape::Prod(fields) };
            let output = match shared.options.failure {
                Failure::None => Shape::Sum(vec![Shape::Unit, result.shape()]),
                Failure::Panic => result.shape(),
            };
            let mut some = Builder::default();
            let input = some.input();
            let injected = some.add(Op::Inject(1, vec![Some(Shape::Unit), None]), vec![input]);
            let some = some.finish(injected);
            Ok(Arc::new(Kernel { index, input: shape, output, literals, args, result, some, shared: Arc::clone(&shared) }))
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
        let functions = self.names.iter().map(|name| {
            let prepare = format!("ddir-prepare:{name}");
            let prepare = instance.get_func(&mut store, &prepare).map(|_| instance.get_typed_func(&mut store, &prepare)).transpose();
            let run = instance.get_typed_func(&mut store, &format!("ddir:{name}"));
            prepare.and_then(|prepare| Ok(Exports { prepare, run: run? })).map_err(|e| format!("`{name}`: {}", text(e)))
        }).collect::<Result<_, _>>()?;
        let alloc = instance.get_typed_func(&mut store, "ddir:alloc").map_err(text)?;
        let reset = instance.get_typed_func(&mut store, "ddir:reset").map_err(text)?;
        Ok(Instance { instance, memory, alloc, reset, functions, prepared: HashMap::new(), store })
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
        let small = instance.memory.data_size(&instance.store) <= IDLE_BYTES && instance.prepared.len() <= IDLE_LITERALS;
        if small { self.idle.lock().unwrap().push(instance); }
    }
}

struct Instance {
    instance: wasmtime::Instance,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    reset: TypedFunc<(), ()>,
    functions: Vec<Exports>,
    /// What `ddir-prepare` gave, by function and literals.
    prepared: HashMap<(usize, Vec<u8>), u32>,
    store: Store<StoreLimits>,
}

/// `ddir-prepare:NAME`, if NAME takes literals, and `ddir:NAME`.
struct Exports { prepare: Option<TypedFunc<u32, u32>>, run: TypedFunc<(u32, u32, u32), u32> }

impl Instance {
    /// What `ddir-type:NAME` says.
    fn type_text(&mut self, name: &str) -> Result<String, String> {
        let get = self.instance.get_typed_func::<(), u32>(&mut self.store, &format!("ddir-type:{name}")).map_err(text)?;
        let at = get.call(&mut self.store, ()).map_err(text)?;
        let bytes = Lanes::new(self.memory.data(&self.store), at).next(None, 1)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| "its type is not text".into())
    }

    /// Pass `rows` of `args`, in place of what was passed before, and give the address of their lanes.
    fn pass(&mut self, args: &Arg<'_>, rows: Range<usize>) -> Result<u32, Failed> {
        self.reset.call(&mut self.store, ())?;
        let mut call = Call { instance: self, lanes: Vec::new() };
        args.write(rows, &mut call)?;
        let lanes = std::mem::take(&mut call.lanes);
        call.alloc(8 * lanes.len(), |bytes| {
            let words = lanes.iter().flat_map(|&(at, len)| [at, len]);
            for (o, word) in bytes.chunks_exact_mut(4).zip(words) { o.copy_from_slice(&word.to_le_bytes()); }
            Ok(())
        })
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
    literals: Option<Type>,
    args: Type,
    result: Type,
    input: Shape,
    output: Shape,
    /// Wraps a column in `Some`. It writes no tags, as `Heap::sum_from_tags` would for each row.
    some: Graph<NumOp>,
    shared: Arc<Shared>,
}

/// Rows to call the function on, which share row `run` of the literals.
struct Batch { run: usize, rows: Range<usize> }

/// Why a batch failed.
enum Error { Literals(Failed), Rows(Failed) }

impl Kernel {
    /// Take the literals from the other arguments: a row for each run of rows that have the same,
    /// and where each run ends.
    fn split(&self, literals: &Type, heap: &mut Heap<'_>, input: Handle) -> (Handle, Vec<usize>, Handle) {
        let rows = heap.rows(&input);
        let mut tuple = |fields: Range<usize>| {
            if fields.is_empty() { return heap.unit(rows); }
            let fields: Vec<Handle> = fields.map(|i| heap.field_of(&input, i)).collect();
            heap.prod(fields)
        };
        let n = literals.fields().len();
        let (all, args) = (tuple(0..n), tuple(n..n + self.args.fields().len()));
        heap.release(input);
        let ends = heap.group_bounds(&all);
        let starts: Vec<usize> = std::iter::once(0).chain(ends.iter().copied()).take(ends.len()).collect();
        let each = heap.gather_rows(&all, &starts);
        heap.release(all);
        (each, ends, args)
    }

    /// What the function made of row `row` of `literals`, once for each instance.
    fn prepare(&self, instance: &mut Instance, literals: &Arg<'_>, row: usize) -> Result<u32, Failed> {
        let mut key = Vec::new();
        literals.write(row..row + 1, &mut key)?;
        let key = (self.index, key);
        if let Some(&prepared) = instance.prepared.get(&key) { return Ok(prepared); }
        self.shared.refuel(&mut instance.store);
        let at = instance.pass(literals, row..row + 1)?;
        let prepare = instance.functions[self.index].prepare.as_ref().expect("checked when loaded");
        let prepared = prepare.call(&mut instance.store, at)?;
        instance.prepared.insert(key, prepared);
        Ok(prepared)
    }

    /// Call the function on one batch and append its results to `out`, which a failure leaves alone.
    fn call(&self, instance: &mut Instance, literals: Option<&Arg<'_>>, args: &Arg<'_>, batch: &Batch, out: &mut Out) -> Result<(), Error> {
        let prepared = literals.map_or(Ok(0), |l| self.prepare(instance, l, batch.run)).map_err(Error::Literals)?;
        // Its own fuel, so that no row pays for what was prepared, whichever came first.
        self.shared.refuel(&mut instance.store);
        let n = batch.rows.len();
        let at = instance.pass(args, batch.rows.clone()).map_err(Error::Rows)?;
        let at = instance.functions[self.index].run.call(&mut instance.store, (n as u32, at, prepared)).map_err(Error::Rows)?;
        // Not a failed row: nothing this function returns can be believed.
        out.read(n, &mut Lanes::new(instance.memory.data(&instance.store), at))
            .unwrap_or_else(|e| panic!("WebAssembly function `{}` returned {e}", self.name()));
        Ok(())
    }
}

impl HostKernel for Kernel {
    fn name(&self) -> &str { &self.shared.names[self.index] }
    fn input(&self) -> &Shape { &self.input }
    fn output(&self) -> &Shape { &self.output }

    fn eval(&self, heap: &mut Heap<'_>, input: Handle) -> Handle {
        let rows = heap.rows(&input);
        let (literals, ends, args) = match &self.literals {
            Some(types) => { let (literals, ends, args) = self.split(types, heap, input); (Some((literals, types)), ends, args) }
            None => (None, vec![rows], input),
        };
        // Copies, at the widths corgi stores: they give lanes, ends and tags to borrow by range.
        let mut publish = |column| corgi::publish(heap, column).expect("a column within corgi's limits");
        let literals = literals.map(|(column, types)| (publish(column), types));
        let literals = literals.as_ref().map(|(column, types)| Arg::new(column.root(), types));
        let args = publish(args);
        let args = Arg::new(args.root(), &self.args);
        let mut out = Out::new(&self.result, rows);
        // The rows that failed, in order.
        let mut failed = Vec::new();

        // Batches yet to run, the first last.
        let mut todo = Vec::new();
        let mut from = 0;
        for (run, &end) in ends.iter().enumerate() {
            todo.extend((from..end).step_by(ROWS).map(|a| Batch { run, rows: a..end.min(a + ROWS) }));
            from = end;
        }
        todo.reverse();
        let (mut instance, mut fresh) = self.shared.take();
        while let Some(batch) = todo.pop() {
            let result = self.call(&mut instance, literals.as_ref(), &args, &batch, &mut out);
            let was_fresh = std::mem::replace(&mut fresh, false);
            let Err(error) = result else { continue };
            // What failed may have left the instance in any state. Another decides.
            (instance, fresh) = (self.shared.fresh(), true);
            match error {
                Error::Rows(_) if batch.rows.len() > 1 => {
                    let Range { start, end } = batch.rows;
                    let middle = start + (end - start) / 2;
                    todo.extend([middle..end, start..middle].map(|half| Batch { rows: half, ..batch }));
                }
                _ if !was_fresh => todo.push(batch),
                Error::Rows(e) | Error::Literals(e) if self.shared.options.failure == Failure::Panic => {
                    panic!("WebAssembly function `{}` failed on a row: {}", self.name(), text(e));
                }
                _ => failed.extend(batch.rows),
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
