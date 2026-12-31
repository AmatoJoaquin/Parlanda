# Compila y firma una versión para repartir. Antes, sube `version` en Cargo.toml.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
# Una versión rota no vuelve sola a la anterior.
cargo test
if ($LASTEXITCODE) { exit $LASTEXITCODE }
cargo build --release --bin parlanda
if ($LASTEXITCODE) { exit $LASTEXITCODE }
cargo run --quiet --bin firmar
exit $LASTEXITCODE
