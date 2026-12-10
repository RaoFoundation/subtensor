use std::{env, fs, path::PathBuf, process::ExitCode};

use risc0_binfmt::{ProgramBinary, compute_image_id};
use sha2::{Digest, Sha256};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1).peekable();
    let wrap = args.next_if_eq("--wrap").is_some();
    let result = (|| -> Result<(), String> {
        let input = PathBuf::from(
            args.next()
                .ok_or("usage: image-id [--wrap] INPUT [OUTPUT]")?,
        );
        let output = args.next().map(PathBuf::from);
        if args.next().is_some() {
            return Err("usage: image-id [--wrap] INPUT [OUTPUT]".into());
        }
        let elf = fs::read(&input).map_err(|error| format!("read {}: {error}", input.display()))?;
        let sha256 = hex::encode(Sha256::digest(&elf));
        let program = if wrap {
            ProgramBinary::new(&elf, risc0_zkos_v1compat::V1COMPAT_ELF).encode()
        } else {
            elf
        };
        let image_id = compute_image_id(&program).map_err(|error| error.to_string())?;
        if let Some(path) = output {
            fs::write(&path, program)
                .map_err(|error| format!("write {}: {error}", path.display()))?;
        }
        println!("sha256={sha256}");
        println!("image_id={image_id}");
        Ok(())
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("pq-guest-image-id: {error}");
            ExitCode::FAILURE
        }
    }
}
