use anyhow::{Context, Result, bail};
use pq_statement::{
    PublicInputs, classical_public, entropy_from_mnemonic, pq_public_hash, pq_seed_from_mini,
    seed_from_entropy,
};
use risc0_zkvm::{ExecutorEnv, ProverOpts, get_prover_server};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const IMAGE_ID_HEX: &str = "63f36e604d0d78d979c0554f66dc6caa65f4c69c58f7cbad154ee562e05143a7";

fn usage() -> ! {
    eprintln!(
        "usage: pq-prover prove (--mini-secret-stdin | --mnemonic-stdin) \
         --pq-pubkey <file> --genesis <hex> --out proof.bin"
    );
    std::process::exit(2);
}

fn secret_line() -> Result<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(Vec::new());
    io::stdin().read_to_end(&mut bytes)?;
    while matches!(bytes.last(), Some(b'\n' | b'\r')) {
        bytes.pop();
    }
    Ok(bytes)
}

fn decode_hex(bytes: &[u8]) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(bytes).context("hex input must be UTF-8")?;
    hex::decode(text).context("invalid hex")
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some("prove") {
        usage();
    }
    let mini_stdin = args.iter().any(|arg| arg == "--mini-secret-stdin");
    let mnemonic_stdin = args.iter().any(|arg| arg == "--mnemonic-stdin");
    if mini_stdin == mnemonic_stdin {
        bail!("select exactly one secret input mode");
    }
    let value = |name: &str| -> Result<PathBuf> {
        let index = args
            .iter()
            .position(|arg| arg == name)
            .context("missing argument")?;
        let value = args.get(index + 1).context("missing argument value")?;
        if value.starts_with("--") {
            bail!("missing value for {name}");
        }
        Ok(PathBuf::from(value))
    };
    let pq_path = value("--pq-pubkey")?;
    let genesis_path = value("--genesis")?;
    let out = value("--out")?;

    let mini = Zeroizing::new(if mini_stdin {
        decode_hex(&secret_line()?)?
    } else {
        // This reference CLI intentionally has no password option. Production wallet integration
        // must define how its passphrase is supplied without exposing it in argv or logs.
        let mnemonic = Zeroizing::new(String::from_utf8(secret_line()?.to_vec())?);
        let entropy = entropy_from_mnemonic(&mnemonic);
        let seed = Zeroizing::new(seed_from_entropy(&entropy, ""));
        seed[..32].to_vec()
    });
    let mini: &[u8; 32] = mini
        .as_slice()
        .try_into()
        .context("mini secret must be exactly 32 bytes (64 hex characters)")?;
    let pq_public = fs::read(pq_path).context("read PQ public key")?;
    let genesis_bytes = decode_hex(genesis_path.to_string_lossy().as_bytes())?;
    let genesis_hash: [u8; 32] = genesis_bytes
        .as_slice()
        .try_into()
        .context("genesis must be exactly 32 bytes")?;
    let address = classical_public(mini, 0);
    let input = PublicInputs {
        address,
        scheme: 0,
        pq_scheme: pq_statement::PQ_SCHEME_ML_DSA_65,
        pq_public_hash: pq_public_hash(&pq_public),
        genesis_hash,
    };
    // PQ key generation is deliberately outside this circuit; C proves only classical ownership
    // and the supplied PQ public-key hash. This does not prove pq_seed_from_mini generated it.
    let _pq_seed = Zeroizing::new(pq_seed_from_mini(mini));

    let guest_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("guest");
    let elf = fs::read(guest_dir.join("target/riscv32im-risc0-zkvm-elf/release/pq-guest-r0"))
        .context("build the pinned guest with ./build-guest.sh")?;
    let elf = risc0_binfmt::ProgramBinary::new(&elf, risc0_zkos_v1compat::V1COMPAT_ELF).encode();
    let image_id = risc0_binfmt::compute_image_id(&elf)?;
    if image_id.to_string() != IMAGE_ID_HEX {
        bail!("guest image ID {image_id} differs from pinned {IMAGE_ID_HEX}; refusing to prove");
    }
    let env = ExecutorEnv::builder()
        .write(&input)?
        .write(mini)?
        .write(&pq_public)?
        .build()?;
    let prover = get_prover_server(&ProverOpts::composite())?;
    let info = prover.prove(env, &elf)?;
    let receipt = prover.compress(&ProverOpts::succinct(), &info.receipt)?;
    receipt.verify(image_id)?;
    fs::write(&out, borsh::to_vec(&receipt)?).context("write succinct Borsh receipt")?;
    eprintln!(
        "wrote {} bytes to {}",
        fs::metadata(&out)?.len(),
        out.display()
    );
    Ok(())
}
