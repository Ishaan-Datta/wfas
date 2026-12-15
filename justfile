[private]
default:
    @just --list --unsorted

build:
    cargo build --locked --workspace

test:
    cargo test --locked --workspace

dist:
    cargo xtask dist
