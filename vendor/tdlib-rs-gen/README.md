> **Vendored into Messenger** from crates.io `tdlib-rs-gen` 1.4.0, the generator behind
> `../tdlib-rs` (licence: MIT OR Apache-2.0, texts in `../tdlib-rs`). One change: in
> `src/metadata.rs`, `def_self_references` also follows bare types (`button:inlineButton`), so a
> cycle through one gets a `Box`. TDLib 1.8.67 and newer need it: `richTextButton` holds an
> `inlineButton` whose `text` is a `RichText` (E0072 without it). Tests: `cargo test -p tdlib-rs-gen`.
