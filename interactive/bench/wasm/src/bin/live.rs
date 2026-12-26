//! Single-client demonstration using the actual DDIR Server. Trusted modules only.
use corgi::{Handle, Heap, HostKernel, Shape};
use ddir_wasm_spike::{engine, valid_name, Handoff, Package, Runtime, MAX_MODULE};
use interactive::{
    lambda, lower, parse,
    server::{parse_point, InputId, Server},
};
use regex::Regex;
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Write},
    sync::Arc,
};
use timely::{progress::Antichain, worker::Worker};
use wasmtime::{bail, ensure, Error, Result};

// Upstream registration is global. Use bounded, reserved parser slots, then
// release their references. Parsed graphs hold their own Arc to each binding.
struct Vacant(String);
impl HostKernel for Vacant {
    fn name(&self) -> &str {
        &self.0
    }
    fn input(&self) -> &Shape {
        &Shape::Unit
    }
    fn output(&self) -> &Shape {
        &Shape::Unit
    }
    fn eval(&self, _: &mut Heap, _: Handle) -> Handle {
        unreachable!("private parser slot")
    }
}

struct Live {
    runtime: Runtime,
    modules: BTreeMap<String, Arc<Package>>,
    imports: BTreeMap<String, Vec<String>>,
    server: Server,
}
impl Live {
    fn install(&mut self, worker: &mut Worker, name: &str, src: &str) -> Result<()> {
        ensure!(!src.contains("wasm_slot_"), "reserved name");
        let import = Regex::new(
            r#"^import wasm (\w+)::(\w+)(?:\(("(?:[^"\\]|\\.)*")\))?(?: then ("(?:[^"\\]|\\.)*"))? as ([a-zA-Z_]\w*);$"#,
        )?;
        let mut aliases = BTreeMap::new();
        let mut modules = Vec::new();
        let mut bindings = Vec::new();
        let mut body = String::new();
        for line in src.lines() {
            if let Some(c) = import.captures(line.trim()) {
                ensure!(body.trim().is_empty(), "imports must precede DDP");
                ensure!(bindings.len() < 32, "too many imports");
                let pkg = self
                    .modules
                    .get(&c[1])
                    .ok_or_else(|| Error::msg("unknown module"))?;
                let param = c
                    .get(3)
                    .map(|p| serde_json::from_str::<String>(p.as_str()))
                    .transpose()?;
                let slot = format!("wasm_slot_{}", bindings.len());
                ensure!(
                    aliases.insert(c[5].to_owned(), slot.clone()).is_none(),
                    "duplicate alias"
                );
                let binding = if let Some(ml) = c.get(4) {
                    let expr: String = serde_json::from_str(ml.as_str())?;
                    pkg.bind_then(&c[2], &slot, param.as_deref(), &expr, Handoff::Direct)?
                } else {
                    pkg.bind(&c[2], &slot, param.as_deref())?
                };
                bindings.push(binding);
                modules.push(c[1].to_owned());
            } else {
                body.push_str(line);
                body.push('\n');
            }
        }
        // Only rewrite call sites, leaving DDP strings and line comments alone.
        let call = Regex::new(r#""(?:[^"\\]|\\.)*"|--[^\n]*|\bcall\s+([a-zA-Z_]\w*)"#)?;
        let ddp = call.replace_all(&body, |c: &regex::Captures| {
            match c.get(1).and_then(|a| aliases.get(a.as_str())) {
                Some(slot) => format!("call {slot}"),
                None => c[0].to_owned(),
            }
        });
        for k in &bindings {
            lambda::register(k.clone())
        }
        let program = std::panic::catch_unwind(|| lower::lower_tree(parse::pipe::parse(&ddp)));
        for k in bindings {
            lambda::register(Arc::new(Vacant(k.name().to_owned())))
        }
        let program = program.map_err(|_| Error::msg("invalid program"))?;
        self.server
            .install(worker, name, &program)
            .map_err(Error::msg)?;
        self.imports.insert(name.into(), modules);
        Ok(())
    }
    fn command(&mut self, worker: &mut Worker, args: &[&str], frame: &[u8]) -> Result<String> {
        let input = InputId::Number(0);
        match *args {
            ["load-wasm", name, "frame", _] => {
                ensure!(valid_name(name), "invalid module name");
                // Retrying an upload must not recompile or replace a live module.
                let p = match self.modules.entry(name.to_owned()) {
                    std::collections::btree_map::Entry::Occupied(entry) => {
                        ensure!(
                            entry.get().digest == Package::digest(frame),
                            "name already bound"
                        );
                        entry.into_mut()
                    }
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(Package::load(&self.runtime, frame)?)
                    }
                };
                return Ok(format!(
                    "{name} sha256={} functions={}",
                    p.digest,
                    p.functions.len()
                ));
            }
            ["describe-wasm", name] => {
                let p = self
                    .modules
                    .get(name)
                    .ok_or_else(|| Error::msg("unknown module"))?;
                return Ok(format!(
                    "{} {:?}",
                    p.digest,
                    p.functions.values().collect::<Vec<_>>()
                ));
            }
            ["drop-wasm", name] => {
                ensure!(
                    !self.imports.values().flatten().any(|s| s == name),
                    "module in use"
                );
                ensure!(self.modules.remove(name).is_some(), "unknown module");
            }
            ["load", name, "begin"] => self.install(worker, name, std::str::from_utf8(frame)?)?,
            ["feed", name, t, ref rows @ ..] => self
                .server
                .feed(name, &input, &rows.join(" "), t.parse()?)
                .map_err(Error::msg)?,
            ["seal", name, t] => {
                self.server
                    .seal(
                        name,
                        &input,
                        &Antichain::from_elem(parse_point(t).map_err(Error::msg)?),
                    )
                    .map_err(Error::msg)?;
                self.server.spin(worker);
            }
            ["peek", trace] => {
                let u = self.server.snapshot(worker, trace).map_err(Error::msg)?;
                return Ok(serde_json::to_string(&u.rows())?);
            }
            ["drop", name] => {
                self.server.drop_program(worker, name).map_err(Error::msg)?;
                self.imports.remove(name);
            }
            _ => bail!("unknown command"),
        }
        Ok(String::new())
    }
}

fn main() {
    timely::execute_directly(|worker| {
        let mut live = Live {
            runtime: engine(true).unwrap(),
            modules: BTreeMap::new(),
            imports: BTreeMap::new(),
            server: Server::new(),
        };
        let mut input = io::stdin().lock();
        let mut header = String::new();
        loop {
            header.clear();
            if input.read_line(&mut header).unwrap() == 0 {
                break;
            }
            let fields: Vec<_> = header.split_whitespace().collect();
            let Some((&id, args)) = fields.split_first() else {
                continue;
            };
            let mut frame = Vec::new();
            match *args {
                ["exit"] => {
                    println!("{id} ok");
                    break;
                }
                ["load-wasm", _, "frame", count] => {
                    let Some(n) = count.parse::<usize>().ok().filter(|&n| n <= MAX_MODULE) else {
                        println!("{id} error invalid frame size");
                        break;
                    };
                    frame.resize(n, 0);
                    if io::Read::read_exact(&mut input, &mut frame).is_err() {
                        break;
                    }
                }
                ["load", name, "begin"] => {
                    let end = format!("{name} end-load");
                    loop {
                        let mut line = String::new();
                        if input.read_line(&mut line).unwrap() == 0 {
                            return;
                        }
                        if line.trim() == end {
                            break;
                        }
                        frame.extend_from_slice(line.as_bytes());
                    }
                }
                _ => (),
            }
            match live.command(worker, args, &frame) {
                Ok(data) => println!("{id} ok {data}"),
                Err(e) => println!("{id} error {}", e.to_string().replace('\n', " ")),
            }
            io::stdout().flush().unwrap();
        }
        // Later programs can depend on earlier ones.
        while !live.imports.is_empty() {
            let before = live.imports.len();
            live.imports
                .retain(|name, _| live.server.drop_program(worker, name).is_err());
            if before == live.imports.len() {
                break;
            }
        }
    });
}
