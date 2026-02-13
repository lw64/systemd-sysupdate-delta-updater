use sha2::{Digest, Sha256};
use std::error::Error;
use std::fs::OpenOptions;
use std::io::Seek;
use std::io::SeekFrom;
use std::num::ParseIntError;
use std::{fs::File, io::Read, os::fd::AsRawFd, path::PathBuf};

pub fn clone_file_for_thread(existing_file: &File) -> Result<File, std::io::Error> {
    // So apparently if you open() the FD in /proc/self/fd a second time, you can
    // actually write to the file from a second thread and that won't mess with
    // the writes from the existing thread.
    //
    // File.try_clone() doesn't work like that actually and, but if we
    // open() again ourselves, that works fine.
    let target_fd_path = PathBuf::from(format!("/proc/self/fd/{}", existing_file.as_raw_fd()));

    OpenOptions::new().write(true).open(&target_fd_path)
}

pub fn measure_sha256sum(
    mut image: &File,
    offset: usize,
    size: usize,
) -> Result<[u8; 32], Box<dyn Error>> {
    image.seek(SeekFrom::Start(offset as u64))?;
    let mut source_take = image.take(size as u64);

    let mut hasher = Sha256::new();
    std::io::copy(&mut source_take, &mut hasher)?;

    let result = hasher.finalize();

    Ok(result[0..32].try_into()?)
}

pub fn print_hexarray(string: &str, array: &[u8]) {
    print!("{string}");
    for byte in array {
        print!("{:02x}", byte);
    }
    println!();
}

pub fn decode_hex(s: &str) -> Result<Vec<u8>, ParseIntError> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16))
        .collect()
}

pub fn new_sealed_size_memfd(memfd_size_bytes: usize) -> Result<memfd::Memfd, Box<dyn Error>> {
    let opts = memfd::MemfdOptions::default().allow_sealing(true);
    let mfd = opts.create("memfd-fixed-size-for-dm-verity")?;

    mfd.as_file().set_len(memfd_size_bytes as u64)?;

    mfd.add_seals(&[memfd::FileSeal::SealShrink, memfd::FileSeal::SealGrow])?;

    mfd.add_seal(memfd::FileSeal::SealSeal)?;

    Ok(mfd)
}
