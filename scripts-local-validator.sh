#!/usr/bin/env bash
# Validador Solana LOCAL para testes (programa ChainDraw + Metaplex Core + ORAO simulado).
D="$(cd "$(dirname "$0")" && pwd)"
exec solana-test-validator --reset --quiet --ledger /tmp/chaindraw-ledger \
  --bpf-program GavfGg8mD94EwtCbB7gyN7qHEsHLjr7BFBNCFtGTMd5L "$D/target/deploy/chaindraw.so" \
  --bpf-program CoREENxT6tW1HoK8ypY1SxRMZTcVPm7R94rH4PZNhX7d "$D/fixtures/mpl_core_program.so" \
  --bpf-program VRFzZoJdhFWL8rkvu87LpKM3RbcVezpMEc6X5GVDr7y "$D/mock-orao/target/deploy/mock_orao.so" \
  --bpf-program ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL "$D/fixtures/spl_associated_token_account-1.1.1.so"
