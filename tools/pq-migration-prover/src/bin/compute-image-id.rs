fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("usage: compute-image-id <guest-elf>");
    let elf = std::fs::read(path)?;
    let elf = risc0_binfmt::ProgramBinary::new(&elf, risc0_zkos_v1compat::V1COMPAT_ELF).encode();
    println!("{}", risc0_binfmt::compute_image_id(&elf)?);
    Ok(())
}
