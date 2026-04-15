# oai-pmh-rs

[![Crates.io](https://img.shields.io/crates/v/oai-pmh-rs.svg)](https://crates.io/crates/oai-pmh-rs)
[![Docs.rs](https://docs.rs/oai-pmh-rs/badge.svg)](https://docs.rs/oai-pmh-rs)
[![License](https://img.shields.io/crates/l/oai-pmh-rs.svg)](https://github.com/thoth-pub/oai-pmh-rs)

A reusable, spec-compliant OAI-PMH 2.0 implementation for Rust.

## Architecture At A Glance

- `oai_pmh_rs::core`
  - Transport-agnostic OAI-PMH protocol engine
  - Request validation, list semantics, resumption token lifecycle, XML response body/envelope helpers
  - `OaiProvider` trait for repository-specific behavior
- `oai_pmh_rs::transport::actix` (feature-gated)
  - Actix GET/POST handlers
  - `text/xml` responses, optional gzip (`Accept-Encoding: gzip`)
  - Transient internal failures mapped to HTTP `503 Service Unavailable` + `Retry-After`

## Features

- Full verb support: `Identify`, `ListMetadataFormats`, `ListSets`, `GetRecord`, `ListIdentifiers`, `ListRecords`
- Protocol error semantics (`badVerb`, `badArgument`, `badResumptionToken`, etc.)
- Core-owned list semantics:
  - date filtering (`from` / `until`)
  - cursor and continuation behavior
  - token encoding/decoding (including backward-compatible decode for legacy tokens missing optional fields)
- XML envelope generation helpers
- Optional Actix integration via `actix` feature

## Cargo Features

- Default features: none
- `actix`: enables Actix adapter (`transport::actix`) and gzip response support

## Core Usage (0.2.x)

Implement `OaiProvider` and call `handle_oai_request`.

```rust
use std::collections::HashMap;
use oai_pmh_rs::core::handle_oai_request;

// params normally come from query/body parsing.
let mut params = HashMap::new();
params.insert("verb".to_string(), "Identify".to_string());

// provider: impl OaiProvider
// let body_xml = handle_oai_request(&params, &provider).await?;
```

Provider responsibilities in `0.2.x`:

- Record and set operations: `identify`, `list_metadata_formats`, `list_sets`, `get_record_header`, `get_record_metadata`
- List source primitives (core builds pagination/tokens on top):
  - `list_source_count(metadata_prefix, set)`
  - `list_source_batch(metadata_prefix, set, offset, limit)`
  - `list_entry_header(entry)`
  - `list_entry_disseminatable(entry, metadata_prefix)`
- Internal error classification: `classify_internal_error`

Useful helpers:

- `handle_oai_request`
- `encode_resumption_token` / `decode_resumption_token`
- `success_document` / `error_document`

## Actix Quick Start

```toml
[dependencies]
actix-web = "4"
oai-pmh-rs = { version = "0.2", features = ["actix"] }
```

```rust
use actix_web::{web, App, HttpServer};
use oai_pmh_rs::transport::actix::{oai_get, oai_post, AppState};

// provider: impl OaiProvider + Clone
let state = web::Data::new(AppState {
    provider,
    retry_after_seconds: 30,
});

HttpServer::new(move || {
    App::new()
        .app_data(state.clone())
        .service(
            web::resource("/")
                .route(web::get().to(oai_get))
                .route(web::post().to(oai_post)),
        )
});
```

Expected HTTP behavior with the Actix adapter:

- Successful protocol responses: HTTP `200` with `text/xml; charset=utf-8`
- Protocol errors (`badArgument`, `badVerb`, etc.): OAI XML error response with HTTP `200`
- Transient internal failures: HTTP `503` with `Retry-After`
- Gzip: enabled when `Accept-Encoding` includes `gzip`

## Migration From 0.1.x

`0.2.x` moves list/token orchestration into core and changes `OaiProvider` accordingly.

Removed from provider:

- `list_records(...)`
- `decode_resumption_token(...)`

Added to provider:

- associated type: `type ListEntry`
- `list_source_count(...)`
- `list_source_batch(...)`
- `list_entry_header(...)`
- `list_entry_disseminatable(...)`
- optional override: `include_complete_list_size(...)`

Core now provides the canonical token helpers:

- `encode_resumption_token(...)`
- `decode_resumption_token(...)`

## Runnable Examples

- `examples/core_minimal.rs` — core-only in-memory provider example
- `examples/actix_server.rs` — minimal Actix integration example

Both compile with:

```bash
cargo check --examples --all-features
```

## Minimum Supported Rust Version (MSRV)

Rust `1.80`+

## License

Apache License 2.0
