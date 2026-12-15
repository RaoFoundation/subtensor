use codec::Encode;
use hex::FromHex;
use node_subtensor::client::RuntimeExecutor;
use node_subtensor_runtime::WASM_BINARY;
use sc_executor::RuntimeVersion;
use sp_core::traits::ReadRuntimeVersion;

fn leb(mut n: u32, out: &mut Vec<u8>) {
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        out.push(if n != 0 { b | 0x80 } else { b });
        if n == 0 {
            break;
        }
    }
}

fn sec(id: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![id];
    leb(u32::try_from(payload.len()).unwrap_or(u32::MAX), &mut out);
    out.extend_from_slice(payload);
    out
}

fn wasm(sections: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"\0asm\x01\0\0\0".to_vec();
    for s in sections {
        out.extend_from_slice(s);
    }
    let mut ver = vec![15];
    ver.extend_from_slice(b"runtime_version");
    ver.extend_from_slice(&RuntimeVersion::default().encode());
    out.extend_from_slice(&sec(0, &ver));
    out
}

fn func_wasm(sig: &[u8], body: &[u8]) -> Vec<u8> {
    let mut types = vec![1, 0x60];
    types.extend_from_slice(sig);
    let mut code = vec![1];
    leb(u32::try_from(body.len()).unwrap_or(u32::MAX), &mut code);
    code.extend_from_slice(body);
    wasm(&[sec(1, &types), sec(3, &[1, 0]), sec(10, &code)])
}

fn accepts(blob: &[u8]) -> bool {
    let mut ext = sp_io::TestExternalities::default();
    RuntimeExecutor::builder()
        .build()
        .read_runtime_version(blob, &mut ext.ext())
        .is_ok()
}

#[test]
fn runtime_wasm_acceptance_rules() {
    // MVP + floats + mutable globals: accepted
    let valid = wasm(&[
        sec(1, &[1, 0x60, 0, 1, 0x7d]),
        sec(3, &[1, 0]),
        sec(6, &[1, 0x7d, 1, 0x43, 0, 0, 0, 0, 0x0b]),
        sec(10, &[1, 7, 0, 0x43, 0, 0, 0x80, 0x3f, 0x0b]),
    ]);
    assert!(accepts(&valid));

    // Disallowed proposals (sign-ext, saturating float-to-int, multi-value)
    assert!(!accepts(&func_wasm(
        &[1, 0x7f, 1, 0x7f],
        &[0, 0x20, 0, 0xc0, 0x0b]
    )));
    assert!(!accepts(&func_wasm(
        &[1, 0x7d, 1, 0x7f],
        &[0, 0x20, 0, 0xfc, 0x00, 0x0b]
    )));
    assert!(!accepts(&func_wasm(
        &[0, 2, 0x7f, 0x7f],
        &[0, 0x41, 0, 0x41, 0, 0x0b]
    )));

    // Wasmtime-8 validator loopholes (DataCount, 13-byte passive data, empty flags=0x04 elem)
    assert!(!accepts(&wasm(&[sec(12, &[0])])));
    assert!(!accepts(&wasm(&[
        sec(5, &[1, 0, 1]),
        sec(11, &[1, 1, 0x0b, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
    ])));
    assert!(!accepts(&wasm(&[
        sec(4, &[1, 0x70, 0, 1]),
        sec(9, &[1, 4, 0x41, 0, 0x0b, 0])
    ])));

    // Uncompilable structures with embedded version (2 memories, 2 tables, non-MVP global inits)
    assert!(!accepts(&wasm(&[sec(5, &[2, 0, 1, 0, 1])])));
    assert!(!accepts(&wasm(&[sec(4, &[2, 0x70, 0, 1, 0x70, 0, 1])])));
    assert!(!accepts(&wasm(&[sec(
        6,
        &[1, 0x7f, 0, 0x41, 1, 0x41, 2, 0x6a, 0x0b]
    )])));
    assert!(!accepts(&wasm(&[sec(
        6,
        &[2, 0x7f, 0, 0x41, 1, 0x0b, 0x7f, 0, 0x23, 0, 0x0b]
    )])));

    // PolkaVM magic unconditionally rejected
    assert!(!accepts(b"PVM\0\x01\x02\x03\x04"));

    // Structural caps: 100_001 exports, 7_654_322-byte body, br_table 65_520 boundary
    let mut exports = Vec::new();
    leb(100_001, &mut exports);
    for i in 0..100_001u32 {
        let name = format!("e{i}");
        leb(u32::try_from(name.len()).unwrap_or(u32::MAX), &mut exports);
        exports.extend_from_slice(name.as_bytes());
        exports.extend_from_slice(&[0, 0]);
    }
    assert!(!accepts(&wasm(&[
        sec(1, &[1, 0x60, 0, 0]),
        sec(3, &[1, 0]),
        sec(7, &exports),
        sec(10, &[1, 2, 0, 0x0b])
    ])));

    let mut big = vec![0];
    big.resize(7_654_322, 0x01);
    big.push(0x0b);
    assert!(!accepts(&func_wasm(&[0, 0], &big)));

    let br_table = |entries: u32| {
        let mut body = vec![0, 0x02, 0x40, 0x41, 0, 0x0e];
        leb(entries, &mut body);
        body.resize(
            body.len()
                .saturating_add(usize::try_from(entries).unwrap_or(usize::MAX))
                .saturating_add(1),
            0,
        );
        body.extend_from_slice(&[0x0b, 0x0b]);
        func_wasm(&[0, 0], &body)
    };
    assert!(accepts(&br_table(65_519)));
    assert!(!accepts(&br_table(65_520)));
}

#[test]
fn finney_code_substitute_and_runtime_pass() {
    let Ok(sub) = Vec::from_hex(include_bytes!(
        "../src/chain_spec/code_substitute_2585476.txt"
    )) else {
        panic!("invalid hex in code_substitute_2585476.txt");
    };
    assert!(accepts(&sub));
    if let Some(bin) = WASM_BINARY {
        assert!(accepts(bin));
    }
}
