//! Wasmtime median-of-11 for the exact no_std production verifier.
use anyhow::{Context, Result};
use std::{env, fs, path::PathBuf, time::Instant};
use wasmtime::{Caller, Engine, Module, Store, TypedFunc};
use wasmtime_wasi::{
    WasiCtxBuilder,
    p1::{self, WasiP1Ctx},
};

fn field(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let kind = args
        .next()
        .context("usage: pq-verify-wasmtime <mini-secret|ledger|evm>")?;
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../pallets/pq-keys/src/fixtures");
    let prefix = format!("r0-{kind}");
    let journal = fs::read(root.join(format!("{prefix}-journal.bin")))?;
    let receipt = fs::read(root.join(format!("{prefix}-succinct.borsh")))?;
    let mut input = Vec::new();
    let statement: &[u8] = match kind.as_str() {
        "mini-secret" => &[0],
        "ledger" => &[2],
        "evm" => &[0x10],
        _ => anyhow::bail!("unknown migration kind"),
    };
    field(&mut input, statement);
    field(&mut input, &journal);
    field(&mut input, &receipt);
    let wasm_path = env::var("PQ_WASM").context("set PQ_WASM to the pq_verify_wasm module")?;
    let wasm = fs::read(wasm_path)?;
    let engine = Engine::default();
    let module = Module::from_binary(&engine, &wasm)?;
    let mut store: Store<WasiP1Ctx> = Store::new(&engine, WasiCtxBuilder::new().build_p1());
    let mut linker = wasmtime::Linker::new(&engine);
    p1::add_to_linker_sync(&mut linker, |ctx| ctx)?;
    // dlmalloc/compiler-builtins can lower slice equality to libc memcmp even
    // in this no_std WASI module. Provide the read-only C ABI primitive; the
    // cryptographic verifier itself remains the exact production source.
    linker.func_wrap(
        "env",
        "memcmp",
        |mut caller: Caller<'_, WasiP1Ctx>, left: i32, right: i32, len: i32| -> i32 {
            let memory = caller.get_export("memory").unwrap().into_memory().unwrap();
            let data = memory.data(&caller);
            let len = len as usize;
            let left = &data[left as usize..left as usize + len];
            let right = &data[right as usize..right as usize + len];
            for (a, b) in left.iter().zip(right) {
                if a != b {
                    return i32::from(*a) - i32::from(*b);
                }
            }
            0
        },
    )?;
    let instance = linker.instantiate(&mut store, &module)?;
    let memory = instance
        .get_memory(&mut store, "memory")
        .context("memory export")?;
    let alloc: TypedFunc<i32, i32> = instance.get_typed_func(&mut store, "alloc")?;
    let verify: TypedFunc<(i32, i32), i32> = instance.get_typed_func(&mut store, "pq_verify")?;
    let mut times = Vec::new();
    for _ in 0..11 {
        let start = Instant::now();
        let ptr = alloc.call(&mut store, input.len() as i32)?;
        memory.write(&mut store, ptr as usize, &input)?;
        assert_eq!(verify.call(&mut store, (ptr, input.len() as i32))?, 1);
        times.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{kind}_wasmtime_verify_median11_ms={:.3} input_bytes={} module_bytes={}",
        times[5],
        input.len(),
        wasm.len()
    );
    Ok(())
}
