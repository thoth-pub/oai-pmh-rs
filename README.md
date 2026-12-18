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

## Core Usage (0.3.x)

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

Provider responsibilities in `0.3.x`:

- Record and set operations: `identify`, `list_metadata_formats`, `list_sets`, `get_record_header`, `get_record_metadata`
- List source primitives (core builds pagination/tokens on top):
  - `list_source_count(metadata_prefix, set, window)`
  - `list_source_batch(metadata_prefix, set, window, after, limit)`
  - `list_entry_cursor(entry)`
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
oai-pmh-rs = { version = "0.3", features = ["actix"] }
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

## Deleted Records

A repository that keeps track of deletions returns the header of a deleted
record with `RecordHeader::deleted` set, from `get_record_header` and
`list_entry_header`, with the time of the deletion as its datestamp. The core
renders `<header status="deleted">` with no `<metadata>` or `<about>`, and
never asks for the record's metadata or whether it is disseminatable. Such a
repository declares `transient` or `persistent` in
`IdentifyData::deleted_record` (`DELETED_RECORD_TRANSIENT`,
`DELETED_RECORD_PERSISTENT`), never `no`.

## Paging By Cursor

Lists are paged by position, not by row number. `list_entry_cursor` names the
place of an entry in the source's own fixed, total order (for example
`"<datestamp>|<identifier>"` for an order by datestamp and then identifier),
and `list_source_batch` returns the entries that come after the cursor it is
given in `after` (`None` for the start). The resumption token carries the
cursor of the last entry read.

A record that does not change therefore keeps its place whatever happens to
the others between two pages, and a harvest never skips it. With row numbers,
one earlier record leaving the range moved every later record up and dropped
one of them silently. A record that changes during a harvest may be delivered
again at its new place, which is what OAI-PMH expects.

`after` returns from a resumption token, so treat it as untrusted input and
answer one you cannot read with a `badResumptionToken` protocol error. A batch
shorter than `limit` ends the list. `list_source_count` is now used only for
`completeListSize`, and only when `include_complete_list_size` allows it.

## Selective Harvesting

`list_source_count` and `list_source_batch` receive the request's datestamp
range as `Option<&DatestampWindow>` (inclusive `from` and `until`, in UTC).
Apply it in your data source, in both methods alike, so that a harvest of
recent changes reads only the matching rows. A provider that ignores the
range still answers correctly, because the core checks each header again, but
it then reads its whole source for every such request.

## Migration From 0.2.x

- `RecordHeader` has a new field, `deleted`. Set it to `false`, or build
  headers with `..RecordHeader::default()`.
- `list_source_count` and `list_source_batch` take a new
  `window: Option<&DatestampWindow>` argument after `set`. A provider may
  ignore it.
- `list_source_batch` takes `after: Option<&str>` in place of `offset`, and
  the new `list_entry_cursor` gives each entry's cursor (see "Paging By
  Cursor"). `list_source_count` no longer drives paging.
- `ResumptionToken` has `after` and a plain `returned_count`; `offset` and
  `scan_offset` are gone. Tokens issued by 0.2.x are refused with
  `badResumptionToken`, so a harvest in progress during the upgrade restarts.
- A header with an empty `set_spec` no longer renders an empty `<setSpec>`.
- `from` and `until` with a time of day (`YYYY-MM-DDThh:mm:ssZ`) are now
  accepted. Before 0.3.0 every such request was refused with `badArgument`.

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
