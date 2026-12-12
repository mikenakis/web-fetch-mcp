fn main() {
    std::process::exit(web_fetch::cli::main(std::env::args().skip(1).collect()));
}
