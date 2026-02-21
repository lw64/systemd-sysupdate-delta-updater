fn main() {
  println!("cargo:rustc-cfg=tokio_allow_from_blocking_fd");
}
