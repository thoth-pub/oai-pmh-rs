//! Actix Web transport adapter for `oai-pmh-rs`.
//!
//! This module provides ready-to-use HTTP handlers that expose the
//! transport-agnostic OAI-PMH core engine over Actix Web.
//!
//! ## Overview
//!
//! The adapter maps HTTP requests to OAI-PMH protocol operations by:
//!
//! - parsing query parameters and form-encoded POST bodies
//! - delegating protocol handling to [`crate::core::handle_oai_request`]
//! - wrapping responses in proper OAI-PMH XML envelopes
//! - handling protocol and internal errors appropriately
//!
//! ## Features
//!
//! - GET and POST handlers (`oai_get`, `oai_post`)
//! - Automatic XML response generation (`text/xml; charset=utf-8`)
//! - Gzip compression when supported by the client
//! - Spec-compliant error responses (`badArgument`, etc.)
//! - Transient error mapping to HTTP `503 Service Unavailable` with `Retry-After`
//!
//! ## Usage
//!
//! Add the `actix` feature and wire the handlers into your Actix application:
//!
//! ```rust,ignore
//! use actix_web::{web, App, HttpServer};
//! use oai_pmh_rs::transport::actix::{oai_get, oai_post, AppState};
//!
//! HttpServer::new(move || {
//!     App::new()
//!         .app_data(web::Data::new(AppState {
//!             provider: my_provider.clone(),
//!             retry_after_seconds: 30,
//!         }))
//!         .route("/oai", web::get().to(oai_get::<MyProvider>))
//!         .route("/oai", web::post().to(oai_post::<MyProvider>))
//! })
//! ```
//!
//! ## Design Notes
//!
//! This module is intentionally thin: it performs HTTP-specific concerns
//! (parameter extraction, headers, compression) while delegating all protocol
//! behaviour to the core engine.

use std::io::Write;

use actix_web::{http::header, web, HttpRequest, HttpResponse};
use flate2::{write::GzEncoder, Compression};

use crate::core::{
    error_document, handle_oai_request, parse_form_encoded, success_document, HandlerError,
    InternalErrorClass, OaiProvider,
};

/// Shared Actix state for OAI handlers.
#[derive(Clone)]
pub struct AppState<P: OaiProvider> {
    /// Repository/provider adapter implementing core protocol callbacks.
    pub provider: P,
    /// `Retry-After` value (seconds) used for transient internal errors.
    pub retry_after_seconds: u64,
}

/// Actix GET handler for OAI requests.
pub async fn oai_get<P: OaiProvider>(
    request: HttpRequest,
    state: web::Data<AppState<P>>,
) -> HttpResponse {
    let params = parse_form_encoded(request.query_string());
    oai_with_params(request, params, state).await
}

/// Actix POST handler for OAI requests.
pub async fn oai_post<P: OaiProvider>(
    request: HttpRequest,
    body: web::Bytes,
    state: web::Data<AppState<P>>,
) -> HttpResponse {
    let mut params = parse_form_encoded(request.query_string());
    match std::str::from_utf8(&body) {
        Ok(body) => params.merge(parse_form_encoded(body)),
        Err(_) => {
            return xml_response(
                &request,
                error_document(
                    &state.provider.repository_url(),
                    &params.values,
                    "badArgument",
                    "Invalid UTF-8 request body",
                ),
            );
        }
    }
    oai_with_params(request, params, state).await
}

async fn oai_with_params<P: OaiProvider>(
    request: HttpRequest,
    params: crate::core::ParsedParams,
    state: web::Data<AppState<P>>,
) -> HttpResponse {
    if params.has_repeated {
        return xml_response(
            &request,
            error_document(
                &state.provider.repository_url(),
                &params.values,
                "badArgument",
                "The request includes repeated arguments",
            ),
        );
    }

    match handle_oai_request(&params.values, &state.provider).await {
        Ok(body) => xml_response(
            &request,
            success_document(&state.provider.repository_url(), &params.values, &body),
        ),
        Err(HandlerError::Protocol(error)) => xml_response(
            &request,
            error_document(
                &state.provider.repository_url(),
                &params.values,
                error.code,
                &error.message,
            ),
        ),
        Err(HandlerError::Internal(error)) => {
            if matches!(
                state.provider.classify_internal_error(&error),
                InternalErrorClass::Transient
            ) {
                transient_service_unavailable(state.retry_after_seconds)
            } else {
                HttpResponse::InternalServerError()
                    .content_type("text/plain; charset=utf-8")
                    .body("Internal Server Error")
            }
        }
    }
}

fn transient_service_unavailable(retry_after_seconds: u64) -> HttpResponse {
    HttpResponse::ServiceUnavailable()
        .insert_header((header::RETRY_AFTER, retry_after_seconds.to_string()))
        .content_type("text/plain; charset=utf-8")
        .body("Service Unavailable")
}

fn xml_response(request: &HttpRequest, body: String) -> HttpResponse {
    if request_accepts_gzip(request) {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        if encoder.write_all(body.as_bytes()).is_err() {
            return HttpResponse::InternalServerError()
                .content_type("text/plain; charset=utf-8")
                .body("Internal Server Error");
        }
        match encoder.finish() {
            Ok(compressed_body) => {
                return HttpResponse::Ok()
                    .insert_header((header::CONTENT_ENCODING, "gzip"))
                    .content_type("text/xml; charset=utf-8")
                    .body(compressed_body);
            }
            Err(_) => {
                return HttpResponse::InternalServerError()
                    .content_type("text/plain; charset=utf-8")
                    .body("Internal Server Error");
            }
        }
    }

    HttpResponse::Ok()
        .content_type("text/xml; charset=utf-8")
        .body(body)
}

fn request_accepts_gzip(request: &HttpRequest) -> bool {
    let Some(value) = request.headers().get(header::ACCEPT_ENCODING) else {
        return false;
    };
    let Ok(value) = value.to_str() else {
        return false;
    };

    value.split(',').any(|item| {
        let mut parts = item.trim().split(';');
        let coding = parts
            .next()
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if coding != "gzip" && coding != "*" {
            return false;
        }
        let quality = parts
            .map(str::trim)
            .find_map(|part| part.strip_prefix("q="))
            .and_then(|value| value.parse::<f32>().ok())
            .unwrap_or(1.0);
        quality > 0.0
    })
}
