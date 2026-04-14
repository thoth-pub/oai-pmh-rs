# oai-pmh-rs

[![Crates.io](https://img.shields.io/crates/v/oai-pmh-rs.svg)](https://crates.io/crates/oai-pmh-rs)
[![Docs.rs](https://docs.rs/oai-pmh-rs/badge.svg)](https://docs.rs/oai-pmh-rs)
[![License](https://img.shields.io/crates/l/oai-pmh-rs.svg)](https://github.com/thoth-pub/oai-pmh-rs)

A robust, spec-compliant implementation of the OAI-PMH 2.0 (Open Archives Initiative Protocol for Metadata Harvesting) for Rust.

This crate provides a reusable, transport-agnostic protocol engine with optional Actix Web integration.

The crate cleanly separates protocol behaviour from repository-specific data access, allowing the same OAI-PMH implementation to be reused across multiple services and applications.

## Features

- Full OAI-PMH verb support:
  - `Identify`
  - `ListMetadataFormats`
  - `ListSets`
  - `GetRecord`
  - `ListIdentifiers`
  - `ListRecords`
- Transport-agnostic core protocol engine
- Spec-compliant request validation and error handling (`badVerb`, `badArgument`, etc.)
- Resumption token handling
- Datestamp filtering (from/until)
- XML response generation (success and error envelopes)
- Optional Actix Web integration (`actix` feature)
- Designed for composability and reuse across repositories

## Crate Layout

- `oai_pmh::core` — transport-agnostic protocol logic and provider trait
- `oai_pmh::transport::actix` — feature-gated HTTP adapter for Actix Web

## Cargo Features

- Default features: none
- `actix`: enables Actix Web handlers and gzip response support

## Quick Start (Core)

Implement `OaiProvider` for your repository adapter, then call `handle_oai_request`:

```rust
use oai_pmh::core::{handle_oai_request, OaiProvider};
use std::collections::HashMap;

// 1) Implement OaiProvider for your adapter type.
// 2) Build request params from query/body.
// 3) Call handle_oai_request(&params, &provider).
```

## Quick Start (Actix)

Enable the `actix` feature and wire handlers:

```toml
[dependencies]
oai-pmh-rs = { version = "0.1", features = ["actix"] }
```

```rust
use actix_web::web;
use oai_pmh::transport::actix::{oai_get, oai_post, AppState};

// AppState holds your OaiProvider implementation and retry-after config.
let _state = web::Data::new(AppState {
    provider: my_provider,
    retry_after_seconds: 30,
});
```

## Minimum Supported Rust Version (MSRV)

This crate targets Rust 1.78 and above.

## Notes

- Metadata payloads are treated as XML fragments; format-specific mapping is handled by host applications
- Repository-specific extensions (for example custom `Identify` descriptions) are provided via the `OaiProvider` implementation
- This crate focuses on protocol correctness and composability rather than storage concerns

## License

Apache License 2.0
