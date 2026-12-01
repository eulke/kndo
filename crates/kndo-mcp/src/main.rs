fn main() -> std::io::Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    kndo_mcp::serve(stdin.lock(), stdout.lock())
}
