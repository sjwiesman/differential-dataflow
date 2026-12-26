//! Experimental Wasm adapter for the upstream DDIR embedding API.
mod abi;
mod consume;
use consume::Consumer;
pub use consume::Handoff;
#[path = "../sdk/src/layout.rs"]
mod layout;
mod negotiated;
use layout::MAX_ROWS;
pub use negotiated::Layout;
#[cfg(test)]
mod boundary;
use corgi::{Handle, Heap, HostKernel, Lens, Shape};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{cell::RefCell, collections::BTreeMap, sync::Arc};
use thread_local::ThreadLocal;
use wasmtime::{
    ensure, Config, Engine, Error, Instance, Memory, Module, Result, Store, StoreLimits,
    StoreLimitsBuilder, TypedFunc,
};

const AREA: usize = 5 << 20;
const FUEL: u64 = 500_000_000;
pub const MAX_MODULE: usize = 16 << 20;

#[derive(Deserialize)]
struct Manifest {
    functions: Vec<Signature>,
}
#[derive(Clone, Deserialize, Debug)]
pub struct Signature {
    pub name: String,
    id: u32,
    args: Vec<Shape>,
    #[serde(default)]
    params: Vec<Shape>,
    pub result: Shape,
    #[serde(default)]
    layouts: Vec<String>,
    #[serde(skip)]
    selected: Layout,
}
fn product(args: &[Shape]) -> Shape {
    if args.is_empty() {
        Shape::Unit
    } else {
        Shape::Prod(args.to_vec())
    }
}

pub struct Package {
    pub digest: String,
    module: Module,
    pub functions: BTreeMap<String, Signature>,
    metered: bool,
}
pub struct Runtime {
    engine: Engine,
    metered: bool,
}
pub fn engine(metered: bool) -> Result<Runtime> {
    let mut config = Config::new();
    config
        .wasm_simd(true)
        .wasm_relaxed_simd(false)
        .wasm_memory64(false)
        .cranelift_nan_canonicalization(true)
        .consume_fuel(metered);
    Ok(Runtime {
        engine: Engine::new(&config)?,
        metered,
    })
}
fn check_export(module: &Module, export: &str, n: usize) -> Result<()> {
    use wasmtime::{ExternType, ValType};
    let Some(ExternType::Func(f)) = module.get_export(export) else {
        wasmtime::bail!("missing {export}")
    };
    ensure!(
        f.params().len() == n
            && f.results().len() == 1
            && f.params()
                .chain(f.results())
                .all(|ty| matches!(ty, ValType::I32)),
        "invalid {export} type"
    );
    Ok(())
}
/// Match identifiers accepted by the demonstration driver's import syntax.
pub fn valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Package {
    pub fn digest(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }
    pub fn load(engine: &Runtime, bytes: &[u8]) -> Result<Arc<Self>> {
        ensure!(bytes.len() <= MAX_MODULE, "oversized module");
        let mut section = None;
        for item in wasmparser::Parser::new(0).parse_all(bytes) {
            if let wasmparser::Payload::CustomSection(c) = item? {
                if c.name() == "ddir.scalar.v1" {
                    ensure!(section.replace(c.data()).is_none(), "duplicate manifest");
                }
            }
        }
        let manifest: Manifest =
            serde_json::from_slice(section.ok_or_else(|| Error::msg("missing ddir.scalar.v1"))?)?;
        let mut functions = BTreeMap::new();
        let mut ids = std::collections::BTreeSet::new();
        for f in manifest.functions {
            ensure!(valid_name(&f.name), "invalid function name");
            ensure!(ids.insert(f.id), "duplicate function id");
            ensure!(
                f.params.is_empty() || f.params == [Shape::List(Box::new(Shape::Int))],
                "spike supports a single static string"
            );
            ensure!(
                abi::nodes(&product(&f.args))? + abi::nodes(&f.result)? <= 1024,
                "signature too large"
            );
            ensure!(
                functions.insert(f.name.clone(), f).is_none(),
                "duplicate function"
            );
        }
        ensure!(!functions.is_empty(), "no exports");
        let module = Module::from_binary(&engine.engine, bytes)?;
        ensure!(module.imports().len() == 0, "imports forbidden");
        use wasmtime::ExternType;
        ensure!(
            matches!(module.get_export("memory"), Some(ExternType::Memory(_))),
            "missing memory"
        );
        for (export, n) in [("reserve", 1), ("prepare", 2), ("eval", 3)] {
            check_export(&module, export, n)?;
        }
        for sig in functions.values_mut() {
            sig.selected = Layout::select(sig, &module)?;
        }
        let pkg = Arc::new(Self {
            module,
            functions,
            digest: Self::digest(bytes),
            metered: engine.metered,
        });
        Ok(pkg)
    }
    pub fn bind(
        self: &Arc<Self>,
        name: &str,
        alias: &str,
        config: Option<&str>,
    ) -> Result<Arc<Kernel>> {
        self.bind_with(name, alias, config, true, None)
    }
    /// Apply a compiled Corgi expression to each guest result batch.
    pub fn bind_then(
        self: &Arc<Self>,
        name: &str,
        alias: &str,
        config: Option<&str>,
        ml: &str,
        mode: Handoff,
    ) -> Result<Arc<Kernel>> {
        self.bind_with(name, alias, config, true, Some((ml, mode)))
    }
    fn bind_with(
        self: &Arc<Self>,
        name: &str,
        alias: &str,
        config: Option<&str>,
        negotiate: bool,
        then: Option<(&str, Handoff)>,
    ) -> Result<Arc<Kernel>> {
        let sig = self
            .functions
            .get(name)
            .ok_or_else(|| Error::msg("unknown export"))?
            .clone();
        ensure!(
            sig.params.len() == usize::from(config.is_some()),
            "wrong static parameters"
        );
        let input = product(&sig.args);
        let consumer = then
            .map(|(ml, mode)| Consumer::new(&sig.result, ml, mode))
            .transpose()?;
        let k = Arc::new(Kernel {
            consumer,
            layout: if then.is_some() && sig.layouts.iter().any(|s| s == "f64_frame_v1") {
                Layout::F64Frame
            } else if negotiate {
                sig.selected
            } else {
                Layout::Generic
            },
            name: alias.into(),
            package: self.clone(),
            config: config.map(String::from),
            in_len: abi::nodes(&input)? * abi::TABLE,
            out_len: abi::nodes(&sig.result)? * abi::TABLE,
            sig,
            input,
            workers: ThreadLocal::new(),
        });
        k.local()?;
        Ok(k)
    }
}
pub struct Kernel {
    consumer: Option<Consumer>,
    layout: Layout,
    name: String,
    package: Arc<Package>,
    config: Option<String>,
    sig: Signature,
    input: Shape,
    in_len: usize,
    out_len: usize,
    workers: ThreadLocal<RefCell<Guest>>,
}
struct Guest {
    entry: negotiated::Entry,
    generic_calls: u64,
    borrowed_calls: u64,
    #[cfg(test)]
    instance: Instance,
    store: Store<StoreLimits>,
    eval: TypedFunc<(u32, u32, u32), u32>,
    memory: Memory,
    base: u32,
    calls: u64,
}
impl Kernel {
    fn instantiate(&self) -> Result<Guest> {
        let mut store = Store::new(
            self.package.module.engine(),
            StoreLimitsBuilder::new()
                .memory_size(32 << 20)
                .memories(1)
                .build(),
        );
        store.limiter(|x| x);
        if self.package.metered {
            store.set_fuel(FUEL)?;
        }
        let instance = Instance::new(&mut store, &self.package.module, &[])?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| Error::msg("missing memory"))?;
        let reserve = instance.get_typed_func::<u32, u32>(&mut store, "reserve")?;
        let prepare = instance.get_typed_func::<(u32, u32), u32>(&mut store, "prepare")?;
        let eval = instance.get_typed_func::<(u32, u32, u32), u32>(&mut store, "eval")?;
        let base = reserve.call(&mut store, AREA as u32)?;
        ensure!(
            base != 0 && base % 16 == 0 && base as usize + AREA <= memory.data_size(&store),
            "bad exchange area"
        );
        let mut h = Heap::new();
        let config = if let Some(p) = &self.config {
            ensure!(p.len() <= 16384, "static parameter too long");
            let bytes = h.u8(p.as_bytes().to_vec());
            let list = h.list_stride(p.len(), 1, bytes).unwrap();
            h.prod([list])
        } else {
            h.unit(1)
        };
        let s = product(&self.sig.params);
        let area = &mut memory.data_mut(&mut store)[base as usize..][..AREA];
        abi::Writer {
            memory: area,
            base,
            pos: abi::nodes(&s)? * 16,
            next: 0,
        }
        .column(&mut h, &config, &s)?;
        h.release(config);
        let code = prepare.call(&mut store, (self.sig.id, base))?;
        ensure!(code == 0, "prepare rejected {} (status {code})", self.name);
        Ok(Guest {
            entry: self.layout.resolve(&instance, &mut store)?,
            generic_calls: 0,
            borrowed_calls: 0,
            #[cfg(test)]
            instance,
            store,
            eval,
            memory,
            base,
            calls: 0,
        })
    }
    fn local(&self) -> Result<&RefCell<Guest>> {
        self.workers
            .get_or_try(|| self.instantiate().map(RefCell::new))
    }
    pub fn layout(&self) -> Layout {
        self.layout
    }
    pub fn borrowed_calls(&self) -> u64 {
        self.local().unwrap().borrow().borrowed_calls
    }
    pub fn direct_comparison(&self) -> bool {
        self.consumer
            .as_ref()
            .is_some_and(|c| c.comparison.is_some())
    }
    pub fn generic_calls(&self) -> u64 {
        self.local().unwrap().borrow().generic_calls
    }
    pub fn calls(&self) -> u64 {
        self.local().unwrap().borrow().calls
    }
    fn batch(&self, g: &mut Guest, h: &mut Heap, x: &Handle) -> Result<Handle> {
        let n = h.rows(x);
        if let Some(y) = g.specialized(h, x, n, self.package.metered, self.consumer.as_ref())? {
            return Ok(y);
        }
        let offset = g.base as usize;
        let area = &mut g.memory.data_mut(&mut g.store)[offset..][..AREA];
        let end = self.in_len + self.out_len;
        area[self.in_len..end].fill(255);
        let mut w = abi::Writer {
            memory: area,
            base: g.base,
            pos: end,
            next: 0,
        };
        w.column(h, x, &self.input)?;
        if self.package.metered {
            g.store.set_fuel(FUEL)?;
        }
        let status = g.eval.call(
            &mut g.store,
            (n as u32, g.base, g.base + self.in_len as u32),
        )?;
        g.calls += 1;
        g.generic_calls += 1;
        ensure!(status == 0, "guest status {status}");
        let y = abi::Reader {
            memory: g.memory.data(&g.store),
            next: offset + self.in_len,
            remaining: 16 << 20,
        }
        .column(h, &self.sig.result, n)?;
        match &self.consumer {
            Some(c) => c.owned(h, y),
            None => Ok(y),
        }
    }
    pub fn run(&self, h: &mut Heap, x: Handle) -> Result<Handle> {
        let n = h.rows(&x);
        if n == 0 {
            h.release(x);
            return Ok(h.empty_for(self.output()));
        }
        let mut g = match self.local() {
            Ok(guest) => guest.borrow_mut(),
            Err(err) => {
                h.release(x);
                return Err(err);
            }
        };
        let mut width = MAX_ROWS;
        if n <= MAX_ROWS {
            match self.batch(&mut g, h, &x) {
                Err(e) if n > 1 && e.is::<abi::Full>() => width = n / 2,
                result => {
                    h.release(x);
                    return result;
                }
            }
        }
        let mut parts = Vec::new();
        let mut sizes = Vec::new();
        let mut i = 0;
        while i < n {
            let len = width.min(n - i);
            let sub = h.gather_spans(&[&x], &[0], &[i], Lens::All(len));
            let result = self.batch(&mut g, h, &sub);
            h.release(sub);
            match result {
                Err(e) if len > 1 && e.is::<abi::Full>() => {
                    width = len / 2;
                    continue;
                }
                Err(e) => {
                    for p in parts {
                        h.release(p)
                    }
                    h.release(x);
                    return Err(e);
                }
                Ok(y) => parts.push(y),
            }
            i += len;
            sizes.push(len);
        }
        h.release(x);
        let out = h.gather_spans(
            &parts.iter().collect::<Vec<_>>(),
            &(0..parts.len()).collect::<Vec<_>>(),
            &vec![0; parts.len()],
            Lens::Each(&sizes),
        );
        for p in parts {
            h.release(p)
        }
        Ok(out)
    }
}
impl HostKernel for Kernel {
    fn name(&self) -> &str {
        &self.name
    }
    fn input(&self) -> &Shape {
        &self.input
    }
    fn output(&self) -> &Shape {
        self.consumer
            .as_ref()
            .map_or(&self.sig.result, |c| &c.output)
    }
    fn eval(&self, h: &mut Heap, x: Handle) -> Handle {
        let n = h.rows(&x);
        self.run(h, x).unwrap_or_else(|e| {
            panic!(
                "Wasm kernel {} {} on {:?} for {n} rows failed: {e:#}",
                self.name,
                self.package.digest,
                std::thread::current().id()
            )
        })
    }
}
