//! Derive a module manifest and typed batch adapters from ordinary functions.
use proc_macro::TokenStream;
use proc_macro2::TokenStream as Tokens;
use quote::{format_ident, quote, ToTokens};
use serde_json::{json, Value};
use syn::{parse_macro_input, Error, FnArg, Item, ItemFn, ItemMod, Meta, Result, ReturnType, Type};

#[proc_macro_attribute]
pub fn module(attr: TokenStream, input: TokenStream) -> TokenStream {
    if !attr.is_empty() {
        return Error::new(
            proc_macro2::Span::call_site(),
            "expected #[ddir_udf::module]",
        )
        .into_compile_error()
        .into();
    }
    expand(parse_macro_input!(input as ItemMod))
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

#[derive(Default)]
struct Exports {
    signatures: Vec<Value>,
    variants: Tokens,
    prepare: Tokens,
    eval: Tokens,
    pairs: Tokens,
    bytes: Tokens,
}
fn expand(mut module: ItemMod) -> Result<Tokens> {
    let Some((_, items)) = &mut module.content else {
        return Err(Error::new_spanned(module, "use an inline module"));
    };
    let mut exports = Exports::default();
    for item in items.iter_mut() {
        if let Item::Fn(f) = item {
            if let Some(i) = f
                .attrs
                .iter()
                .position(|a| a.path().is_ident("scalar") || a.path().is_ident("vector"))
            {
                let attr = f.attrs.remove(i);
                exports.add(f, attr)?;
            }
        }
    }
    if exports.signatures.is_empty() {
        return Err(Error::new_spanned(
            module,
            "expected at least one #[scalar] or #[vector] function",
        ));
    }
    items.push(Item::Verbatim(exports.render()));
    Ok(quote!(#module))
}

// The v1 SDK intentionally accepts a small vocabulary of concrete types.
// These are source spellings: a proc macro cannot resolve user type aliases.
fn key(t: &Type) -> String {
    t.to_token_stream().to_string().replace(' ', "")
}
fn input(
    t: &Type,
    vector: bool,
    s: &syn::Ident,
    a: &syn::Ident,
) -> Result<(Value, Tokens, Tokens)> {
    let lane = quote!(#a.iter().copied());
    let row = quote!(#a.iter());
    Ok(match (vector, key(t).as_str()) {
        (false, "f64") | (true, "&[f64]") => (json!("Float"), quote!(c.floats()), lane),
        (false, "i64") | (true, "&[i64]") => (json!("Int"), quote!(c.ints(#s)), lane),
        (false, "&[f64]") | (true, "Lists<'_,f64>" | "Lists<f64>") => {
            (json!({"List":"Float"}), quote!(c.float_lists()), row)
        }
        (false, "&[i64]") | (true, "Lists<'_,i64>" | "Lists<i64>") => {
            (json!({"List":"Int"}), quote!(c.int_lists(#s)), row)
        }
        (false, "Bytes<'_>" | "Bytes") | (true, "ByteLists<'_>" | "ByteLists") => {
            (json!({"List":"Int"}), quote!(c.bytes(#s)), row)
        }
        (false, "Option<i64>") => (
            json!({"Sum":["Unit","Int"]}),
            quote!(c.options(#s)),
            quote!(#a),
        ),
        _ => {
            return Err(Error::new_spanned(
                t,
                if vector {
                    "unsupported vector input, expected a slice, Lists or ByteLists"
                } else {
                    "unsupported scalar input, expected f64, i64, &[f64], &[i64], Bytes or Option<i64>"
                },
            ))
        }
    })
}
struct Output {
    shape: Value,
    storage: Tokens,
    init: Tokens,
    byte: bool,
}
fn output(t: &Type, vector: bool) -> Result<Output> {
    let (shape, storage, init, byte) = match (vector, key(t).as_str()) {
        (false, "f64") | (true, "&mut[f64]") => (
            json!("Float"),
            quote!(Vec<f64>),
            quote!(out.resize(n,0.0);),
            false,
        ),
        (false, "i64") | (true, "&mut[i64]") => (
            json!("Int"),
            quote!(Vec<i64>),
            quote!(out.resize(n,0);),
            false,
        ),
        (false, "bool" | "u8") | (true, "&mut[u8]") => (
            json!("Int"),
            quote!(Vec<u8>),
            quote!(out.resize(n,0);),
            true,
        ),
        (false, "Option<i64>") => (
            json!({"Sum":["Unit","Int"]}),
            quote!(sdk::Nullable<Vec<i64>>),
            quote!(),
            false,
        ),
        (false, "(i64,i64)") => (
            json!({"Prod":["Int","Int"]}),
            quote!(sdk::Pair<Vec<i64>, Vec<i64>>),
            quote!(),
            false,
        ),
        (false, "Option<(i64,i64)>") => (
            json!({"Sum":["Unit",{"Prod":["Int","Int"]}]}),
            quote!(sdk::Nullable<sdk::Pair<Vec<i64>, Vec<i64>>>),
            quote!(),
            false,
        ),
        (true, "&mutNestedLists<i64>") => (
            json!({"List":{"List":"Int"}}),
            quote!(::ddir_udf::NestedLists<i64>),
            quote!(),
            false,
        ),
        _ => {
            return Err(Error::new_spanned(
                t,
                if vector {
                    "expected final output &mut [f64], &mut [i64], &mut [u8] or &mut NestedLists<i64>"
                } else {
                    "unsupported scalar result"
                },
            ))
        }
    };
    Ok(Output {
        shape,
        storage,
        init,
        byte,
    })
}
impl Exports {
    fn add(&mut self, f: &ItemFn, attr: syn::Attribute) -> Result<()> {
        let vector = attr.path().is_ident("vector");
        let mut in_place = false;
        let mut prepare = None::<syn::Ident>;
        if !matches!(attr.meta, Meta::Path(_)) {
            attr.parse_nested_meta(|m| {
                if m.path.is_ident("in_place") && vector {
                    in_place = true;
                    Ok(())
                } else if m.path.is_ident("prepare") {
                    prepare = Some(m.value()?.parse()?);
                    Ok(())
                } else {
                    Err(m.error("expected prepare = function or #[vector(in_place)]"))
                }
            })?;
        }
        let sig = &f.sig;
        if sig.asyncness.is_some() || sig.unsafety.is_some() || !sig.generics.params.is_empty() {
            return Err(Error::new_spanned(
                sig,
                "expected a safe synchronous function with concrete types",
            ));
        }
        let name = &sig.ident;
        let mut args = sig
            .inputs
            .iter()
            .map(|a| match a {
                FnArg::Typed(p) => Ok(&*p.ty),
                _ => Err(Error::new_spanned(a, "unexpected receiver")),
            })
            .collect::<Result<Vec<_>>>()?;
        let (state, build, pass, params) = if let Some(p) = prepare {
            let Some(Type::Reference(r)) = args.first() else {
                return Err(Error::new_spanned(sig, "prepare requires a leading &State"));
            };
            if r.mutability.is_some() {
                return Err(Error::new_spanned(r, "prepared state must be shared"));
            }
            let ty = &r.elem;
            args.remove(0);
            (
                quote!(#ty),
                quote!({
                    let Some(config)=rt.config(params) else{return 2};
                    let Ok(state)=super::#p(config) else{return 3};
                    state
                }),
                quote!(&slot.prepared,),
                json!([{"List":"Int"}]),
            )
        } else {
            (quote!(()), quote!(()), quote!(), json!([]))
        };
        let ret =
            match (&sig.output, vector) {
                (ReturnType::Type(_, t), false) => &**t,
                (ReturnType::Default, true) if in_place => {
                    if args.iter().map(|t| key(t)).collect::<Vec<_>>() != ["&mut[f64]", "&[f64]"] {
                        return Err(Error::new_spanned(
                            sig,
                            "in_place expects (&mut [f64], &[f64])",
                        ));
                    }
                    args[0]
                }
                (ReturnType::Default, true) => args
                    .pop()
                    .ok_or_else(|| Error::new_spanned(sig, "missing vector output"))?,
                _ => return Err(Error::new_spanned(
                    sig,
                    "scalar functions return a value, vector functions write to a mutable column",
                )),
            };
        let Output {
            shape,
            storage,
            init,
            byte,
        } = output(ret, vector)?;
        let n = args.len();
        let mut shapes = vec![];
        let mut bindings = Tokens::new();
        let mut actual = vec![];
        let mut lanes = vec![];
        let mut scratch = vec![];
        let first = if in_place {
            Some(syn::parse_quote!(&[f64]))
        } else {
            None::<Type>
        };
        for (i, &ty) in args.iter().enumerate() {
            let ty = if i == 0 {
                first.as_ref().unwrap_or(ty)
            } else {
                ty
            };
            let s = format_ident!("_scratch{i}");
            let a = format_ident!("a{i}");
            let (shape, read, one) = input(ty, vector, &s, &a)?;
            bindings.extend(quote!(let #a=#read;));
            actual.push(a);
            lanes.push(one);
            shapes.push(shape);
            scratch.push(s);
        }
        let id = self.signatures.len() as u32;
        let v = format_ident!("F{id}");
        self.variants
            .extend(quote!(#v(sdk::Slot<#state,#storage,#n>),));
        self.prepare
            .extend(quote!(#id=>Binding::#v(sdk::Slot::new(#build)),));
        let call = quote!(super::#name(#pass #(#actual),*));
        let body = if in_place {
            quote!(out.extend_from_slice(a0);super::#name(#pass out,a1);)
        } else if vector {
            quote!(#init super::#name(#pass #(#actual,)* out);)
        } else {
            let value = if key(ret) == "bool" {
                quote!(u8::from(#call))
            } else {
                call
            };
            // Zip borrowed lanes, so LLVM sees a bounded loop with no per-element
            // capacity checks for dense results. Complex outputs append compactly.
            let (mut iter, mut pattern, write) = if init.is_empty() {
                (quote!(0..n), quote!(_), quote!(out.put(#value);))
            } else {
                (quote!(out.iter_mut()), quote!(dst), quote!(*dst=#value;))
            };
            for (a, lane) in actual.iter().zip(lanes) {
                iter = quote!((#iter).zip(#lane));
                pattern = quote!((#pattern,#a));
            }
            quote!(#init for #pattern in #iter { #write })
        };
        self.eval.extend(quote! {
            Binding::#v(slot)=>{
                let [#(#scratch),*]=&mut slot.scratch;
                #bindings
                let out=&mut slot.out;
                out.reset();
                #body
                out.emit(d);
            }
        });
        let mut layouts = vec![];
        if shapes == [json!("Float"), json!("Float")] && shape == "Float" {
            layouts.extend(["f64_pair_v1", "f64_frame_v1"]);
            let body = if in_place {
                quote!(super::#name(#pass x,y);)
            } else if vector {
                quote!(slot.out.clear();slot.out.resize(x.len(),0.0);super::#name(#pass x,y,&mut slot.out);x.copy_from_slice(&slot.out);)
            } else {
                quote!(for (a,b) in x.iter_mut().zip(y){*a=super::#name(#pass *a,*b);})
            };
            self.pairs.extend(quote!(Binding::#v(slot)=>{#body 0},));
        }
        if byte
            && n == 1
            && matches!(
                key(args[0]).as_str(),
                "Bytes" | "Bytes<'_>" | "ByteLists" | "ByteLists<'_>"
            )
        {
            layouts.push("bytes_to_u8_v1");
            let body = if vector {
                quote!(super::#name(#pass rows,out);)
            } else {
                quote!(for (row,dst) in rows.iter().zip(out){*dst=super::#name(#pass row) as u8;})
            };
            self.bytes.extend(quote!(Binding::#v(slot)=>{#body 0},));
        }
        self.signatures.push(json!({"id":id,"name":name.to_string(),"params":params,"args":shapes,"result":shape,"layouts":layouts}));
        Ok(())
    }

    fn render(self) -> Tokens {
        let Self {
            signatures,
            variants,
            prepare,
            eval,
            pairs,
            bytes,
        } = self;
        let json = json!({"functions":signatures}).to_string();
        let len = json.len();
        let manifest = syn::LitByteStr::new(json.as_bytes(), proc_macro2::Span::call_site());
        let export = quote!(#[cfg_attr(target_arch="wasm32",unsafe(no_mangle))]);
        quote! {
            #[allow(dead_code,unused_variables,unused_imports,unreachable_patterns,clippy::large_enum_variant)]
            mod __ddir{
                use super::*;
                use ::ddir_udf::abi::{self as sdk,Column};
                #[used]
                #[cfg_attr(target_arch="wasm32",unsafe(link_section="ddir.scalar.v1"))]
                static MANIFEST:[u8;#len]=*#manifest;
                enum Binding{#variants}
                std::thread_local!{static STATE:std::cell::RefCell<sdk::Runtime<Binding>>=Default::default();}
                #export pub extern "C" fn reserve(size:u32)->u32{
                    STATE.with_borrow_mut(|rt|rt.reserve(size))
                }
                #export pub extern "C" fn prepare(id:u32,params:u32)->u32{
                    STATE.with_borrow_mut(|rt|{
                        rt.binding=Some(match id{#prepare _=>return 4});
                        0
                    })
                }
                #export pub extern "C" fn eval(n:u32,input:u32,output:u32)->u32{
                    STATE.with_borrow_mut(|rt|rt.eval(n,input,output,|b,c,n,d|match b{#eval}))
                }
                fn pair(n:u32,frame:bool)->u32{
                    STATE.with_borrow_mut(|rt|rt.pair(n,frame,|b,x,y|match b{#pairs _=>4}))
                }
                #export pub extern "C" fn eval_f64_pair_v1(n:u32)->u32{pair(n,false)}
                #export pub extern "C" fn eval_f64_frame_v1(n:u32)->u32{pair(n,true)}
                #export pub extern "C" fn eval_bytes_to_u8_v1(n:u32,len:u32)->u32{
                    STATE.with_borrow_mut(|rt|rt.bytes(n,len,|b,rows,out|match b{#bytes _=>4}))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    #[test]
    fn signatures_match_across_authoring_styles() {
        let mut e = Exports::default();
        e.add(
            &parse_quote!(
                fn f(x: f64, y: f64) -> f64 {}
            ),
            parse_quote!(#[scalar]),
        )
        .unwrap();
        e.add(
            &parse_quote!(
                fn g(x: &[f64], y: &[f64], out: &mut [f64]) {}
            ),
            parse_quote!(#[vector]),
        )
        .unwrap();
        e.add(
            &parse_quote!(
                fn h(x: &mut [f64], y: &[f64]) {}
            ),
            parse_quote!(#[vector(in_place)]),
        )
        .unwrap();
        for f in e.signatures {
            assert_eq!(f["args"], json!(["Float", "Float"]));
            assert_eq!(f["result"], "Float");
            assert_eq!(f["layouts"], json!(["f64_pair_v1", "f64_frame_v1"]));
        }
    }

    #[test]
    fn reject_unsupported_signatures() {
        for (m, msg) in [
            (
                parse_quote!(
                    mod m;
                ),
                "inline",
            ),
            (
                parse_quote!(
                    mod m {
                        #[scalar]
                        fn f(x: String) -> f64 {}
                    }
                ),
                "unsupported scalar input",
            ),
            (
                parse_quote!(
                    mod m {
                        #[scalar(prepare=load)]
                        fn f(x: &mut State) -> f64 {}
                    }
                ),
                "shared",
            ),
            (
                parse_quote!(
                    mod m {
                        #[vector]
                        fn f(x: &[f64]) {}
                    }
                ),
                "final output",
            ),
            (
                parse_quote!(
                    mod m {
                        #[vector(in_place)]
                        fn f(x: &mut [i64]) {}
                    }
                ),
                "in_place expects",
            ),
            (
                parse_quote!(
                    mod m {
                        #[scalar]
                        fn f() -> Vec<i64> {}
                    }
                ),
                "unsupported scalar result",
            ),
        ] {
            let err = expand(m).unwrap_err();
            assert!(err.to_string().contains(msg), "{err}");
        }
    }
}
