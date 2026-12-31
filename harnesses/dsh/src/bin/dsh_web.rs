fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args != ["--orca-models-json"] {
        args.insert(0, "web".to_string());
    }
    harness_core::run_main(|| dsh_harness::run_profile(&args, true));
}
