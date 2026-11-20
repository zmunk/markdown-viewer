powershell.exe -NoProfile -Command '
    $env:CARGO_HTTP_CHECK_REVOKE = "false"
    cargo build --release
' && chmod +x ./target/release/markdown-viewer.exe

