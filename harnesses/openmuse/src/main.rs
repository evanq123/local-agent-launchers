fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    harness_core::run_main(|| openmuse_harness::run(&args));
}
