//! Transport-agnostic OAI-PMH core engine.
//!
//! This module implements the full OAI-PMH 2.0 protocol flow, including
//! request validation, verb dispatch, pagination, filtering, and XML
//! response rendering. It is designed to be reused across different
//! transports (HTTP frameworks, background jobs, etc.) and storage layers.
//!
//! ## Responsibilities
//!
//! - Protocol data models and error types
//! - [`OaiProvider`] trait for repository integration
//! - Request parsing and validation (including argument rules and errors)
//! - Resumption token encoding/decoding and pagination semantics
//! - Datestamp parsing, normalization, and filtering
//! - XML rendering for all OAI-PMH responses (success and error envelopes)
//!
//! ## Usage
//!
//! The core engine is used by:
//!
//! 1. Implementing [`OaiProvider`] for your repository or data source
//! 2. Parsing incoming request parameters into a `HashMap<String, String>`
//! 3. Calling [`handle_oai_request`] to produce the verb-specific XML fragment
//! 4. Wrapping the result using [`success_document`] or [`error_document`]
//!
//! ## Design
//!
//! The core owns all protocol behaviour (including pagination and filtering),
//! while the provider supplies repository-specific data access.
//!
//! This separation ensures:
//!
//! - strict adherence to the OAI-PMH specification
//! - consistent behaviour across different repositories
//! - minimal duplication of protocol logic
//! - flexibility in storage and transport implementations
//!

use std::collections::HashMap;

use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use quick_xml::escape::escape;
use serde::{Deserialize, Serialize};

/// OAI-PMH protocol-level error.
///
/// These map to `<error code="...">...</error>` elements in XML responses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError {
    /// OAI-PMH error code (`badVerb`, `badArgument`, `idDoesNotExist`, etc.).
    pub code: &'static str,
    /// Human-readable error message.
    pub message: String,
}

/// Classification used by transport adapters for internal failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InternalErrorClass {
    /// Temporary failure (for example upstream timeout), suitable for retry.
    Transient,
    /// Non-transient failure.
    Fatal,
}

/// Error returned from provider callbacks.
#[derive(Debug)]
pub enum ProviderError<E> {
    /// Protocol-level OAI error.
    Protocol(ProtocolError),
    /// Implementation/internal error.
    Internal(E),
}

/// Error returned by [`handle_oai_request`].
#[derive(Debug)]
pub enum HandlerError<E> {
    /// Protocol-level OAI error.
    Protocol(ProtocolError),
    /// Implementation/internal error.
    Internal(E),
}

impl<E> From<ProtocolError> for ProviderError<E> {
    fn from(value: ProtocolError) -> Self {
        Self::Protocol(value)
    }
}

impl<E> From<ProviderError<E>> for HandlerError<E> {
    fn from(value: ProviderError<E>) -> Self {
        match value {
            ProviderError::Protocol(error) => Self::Protocol(error),
            ProviderError::Internal(error) => Self::Internal(error),
        }
    }
}

impl<E> From<ProtocolError> for HandlerError<E> {
    fn from(value: ProtocolError) -> Self {
        Self::Protocol(value)
    }
}

/// Supported OAI metadata prefixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetadataPrefix {
    /// Dublin Core (`oai_dc`).
    OaiDc,
    /// OpenAIRE (`oai_openaire`).
    OaiOpenaire,
    /// MARCXML (`marcxml`).
    MarcXml,
}

impl MetadataPrefix {
    /// Returns the OAI wire name for the prefix.
    pub fn as_str(self) -> &'static str {
        match self {
            MetadataPrefix::OaiDc => "oai_dc",
            MetadataPrefix::OaiOpenaire => "oai_openaire",
            MetadataPrefix::MarcXml => "marcxml",
        }
    }

    /// Returns the schema URL advertised in `ListMetadataFormats`.
    pub fn schema(self) -> &'static str {
        match self {
            MetadataPrefix::OaiDc => "http://www.openarchives.org/OAI/2.0/oai_dc.xsd",
            MetadataPrefix::OaiOpenaire => {
                "https://www.openaire.eu/schema/repo-lit/4.0/openaire.xsd"
            }
            MetadataPrefix::MarcXml => {
                "https://www.loc.gov/standards/marcxml/schema/MARC21slim.xsd"
            }
        }
    }

    /// Returns the XML namespace advertised in `ListMetadataFormats`.
    pub fn namespace(self) -> &'static str {
        match self {
            MetadataPrefix::OaiDc => "http://www.openarchives.org/OAI/2.0/oai_dc/",
            MetadataPrefix::OaiOpenaire => "http://namespace.openaire.eu/schema/oaire/",
            MetadataPrefix::MarcXml => "https://www.loc.gov/standards/marcxml/",
        }
    }
}

impl TryFrom<&str> for MetadataPrefix {
    type Error = ProtocolError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "oai_dc" => Ok(Self::OaiDc),
            "oai_openaire" => Ok(Self::OaiOpenaire),
            "marcxml" => Ok(Self::MarcXml),
            other => Err(ProtocolError {
                code: "cannotDisseminateFormat",
                message: format!("Unsupported metadataPrefix {other}"),
            }),
        }
    }
}

/// Supported OAI-PMH datestamp granularities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DatestampGranularity {
    /// `YYYY-MM-DD`
    Day,
    /// `YYYY-MM-DDThh:mm:ssZ`
    Second,
}

/// Resumption token payload used for list continuation.
///
/// A token names the last source entry the previous page read, through the
/// provider's own cursor for it ([`OaiProvider::list_entry_cursor`]), and
/// never a row number: a harvest then misses no record when the source
/// changes between two pages. Tokens issued before 0.3.0 counted rows; they
/// do not decode, and are answered with `badResumptionToken`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumptionToken {
    /// Cursor of the last source entry read, `None` before the first page.
    pub after: Option<String>,
    /// Requested metadata prefix.
    pub metadata_prefix: MetadataPrefix,
    /// Optional requested set.
    pub set: Option<String>,
    /// `true` for `ListIdentifiers`, `false` for `ListRecords`.
    pub identifiers_only: bool,
    /// Optional `from` filter in canonical OAI form.
    pub from: Option<String>,
    /// Optional `until` filter in canonical OAI form.
    pub until: Option<String>,
    /// Filter granularity when date filters are present.
    pub granularity: Option<DatestampGranularity>,
    /// Cumulative number of records returned so far.
    pub returned_count: i64,
}

const LIST_PAGE_LIMIT: i64 = 50;

/// `deletedRecord` value of a repository that keeps no information about
/// deletions. Such a repository must never return a deleted header.
pub const DELETED_RECORD_NO: &str = "no";
/// `deletedRecord` value of a repository that reports deletions without
/// promising to keep them for ever.
pub const DELETED_RECORD_TRANSIENT: &str = "transient";
/// `deletedRecord` value of a repository that keeps every deletion, with no
/// time limit.
pub const DELETED_RECORD_PERSISTENT: &str = "persistent";

/// Data required for rendering an `Identify` response.
#[derive(Debug, Clone)]
pub struct IdentifyData {
    pub repository_name: String,
    pub base_url: String,
    pub admin_email: String,
    pub earliest_datestamp: String,
    /// Deleted-record support declared by the repository: `no`, `transient`
    /// or `persistent` (see [`DELETED_RECORD_NO`] and its siblings).
    pub deleted_record: String,
    pub granularity: String,
    pub compressions: Vec<String>,
    pub identifier_scheme: String,
    pub repository_identifier: String,
    pub identifier_delimiter: String,
    pub sample_identifier: String,
    pub descriptions: Vec<String>,
}

/// Data required for rendering a `set` in `ListSets`.
#[derive(Debug, Clone)]
pub struct SetRecord {
    pub spec: String,
    pub name: String,
    pub description_xml: Option<String>,
}

/// Inclusive datestamp range of a list request (`from` and `until`).
///
/// A day-granularity `from` starts at `00:00:00Z` and a day-granularity
/// `until` ends at `23:59:59Z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatestampWindow {
    /// Earliest datestamp selected, if the request gave `from`.
    pub from: Option<DateTime<Utc>>,
    /// Latest datestamp selected, if the request gave `until`.
    pub until: Option<DateTime<Utc>>,
}

/// Header information for one OAI record.
#[derive(Debug, Clone, Default)]
pub struct RecordHeader {
    pub identifier: String,
    /// Datestamp of the record. For a deleted record, the time of deletion.
    pub datestamp: String,
    /// Set the record belongs to. An empty value renders no `<setSpec>`.
    pub set_spec: String,
    pub about_xml: Vec<String>,
    /// Marks a deleted record: the header is rendered with
    /// `status="deleted"`, and no `<metadata>` or `<about>` follows it.
    ///
    /// The core never asks the provider for a deleted record's metadata, nor
    /// whether it is disseminatable: a deleted record is reported for every
    /// metadata prefix. A repository that returns deleted headers must not
    /// declare `no` in [`IdentifyData::deleted_record`].
    pub deleted: bool,
}

/// Internal list-page representation used by the core renderer.
#[derive(Debug, Clone)]
pub struct RecordPage {
    pub records: Vec<RecordHeader>,
    pub cursor: i64,
    pub complete_list_size: Option<i64>,
    pub next_token: Option<String>,
    pub terminal_resumption_token: bool,
}

/// Repository adapter contract for the OAI-PMH core engine.
///
/// The provider exposes repository operations and list *source* primitives.
/// Core owns list pagination/token semantics, date filtering, and XML protocol envelopes.
#[async_trait]
pub trait OaiProvider: Clone + Send + Sync + 'static {
    /// Provider/internal error type.
    type Error: std::fmt::Display + Send + Sync + 'static;
    /// One source row/item used to build list responses.
    type ListEntry: Send + Sync;

    /// Public base URL for this repository.
    fn repository_url(&self) -> String;

    /// Returns data for `Identify`.
    async fn identify(&self) -> Result<IdentifyData, ProviderError<Self::Error>>;

    /// Returns available metadata prefixes.
    ///
    /// If `identifier` is present, this should return item-level available formats.
    async fn list_metadata_formats(
        &self,
        identifier: Option<&str>,
    ) -> Result<Vec<MetadataPrefix>, ProviderError<Self::Error>>;

    /// Returns all sets supported by the repository.
    async fn list_sets(&self) -> Result<Vec<SetRecord>, ProviderError<Self::Error>>;

    /// Returns a record header for `GetRecord`.
    ///
    /// For a deleted record, return the header with
    /// [`RecordHeader::deleted`] set; `get_record_metadata` is then not
    /// called.
    async fn get_record_header(
        &self,
        identifier: &str,
        metadata_prefix: MetadataPrefix,
    ) -> Result<RecordHeader, ProviderError<Self::Error>>;

    /// Returns metadata XML fragment for one record.
    async fn get_record_metadata(
        &self,
        identifier: &str,
        metadata_prefix: MetadataPrefix,
    ) -> Result<String, ProviderError<Self::Error>>;

    /// Returns the number of source items for `completeListSize`.
    ///
    /// Called only when [`Self::include_complete_list_size`] allows the
    /// attribute; paging never depends on it. `set` is the raw set spec from
    /// request/token, and `window` the request's datestamp range, `None` when
    /// it gave neither `from` nor `until`.
    async fn list_source_count(
        &self,
        metadata_prefix: MetadataPrefix,
        set: Option<&str>,
        window: Option<&DatestampWindow>,
    ) -> Result<i64, ProviderError<Self::Error>>;

    /// Returns up to `limit` source items that come after `after`, in the
    /// source's own fixed order.
    ///
    /// `after` is the value [`Self::list_entry_cursor`] gave for the last
    /// entry of the previous batch, or `None` for the start. It comes back
    /// from a resumption token, so it is caller-controlled input: answer one
    /// that cannot be read with a `badResumptionToken` protocol error. The
    /// order must be total and must not depend on `after` (for example
    /// "datestamp, then identifier"), so that an entry which does not change
    /// keeps its place whatever happens to the others.
    ///
    /// A batch shorter than `limit` tells the core that the source is
    /// exhausted.
    ///
    /// `window` is the request's datestamp range, `None` when it gave neither
    /// `from` nor `until`. A provider should narrow its source to it (for
    /// example in its database query), so that a selective harvest does not
    /// read the whole repository. It may also ignore it: the core checks
    /// every header against the range again.
    async fn list_source_batch(
        &self,
        metadata_prefix: MetadataPrefix,
        set: Option<&str>,
        window: Option<&DatestampWindow>,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Self::ListEntry>, ProviderError<Self::Error>>;

    /// The position of one source entry in the source's order, as
    /// [`Self::list_source_batch`] reads it back in `after`.
    fn list_entry_cursor(&self, entry: &Self::ListEntry) -> String;

    /// Maps one source entry to an OAI record header.
    fn list_entry_header(&self, entry: &Self::ListEntry) -> RecordHeader;

    /// Returns whether the entry can be disseminated in the requested prefix.
    async fn list_entry_disseminatable(
        &self,
        entry: &Self::ListEntry,
        metadata_prefix: MetadataPrefix,
    ) -> Result<bool, ProviderError<Self::Error>>;

    /// Controls whether `completeListSize` is emitted for list responses.
    ///
    /// The default omits `completeListSize` whenever date filtering is active.
    fn include_complete_list_size(
        &self,
        _metadata_prefix: MetadataPrefix,
        date_filter_active: bool,
    ) -> bool {
        !date_filter_active
    }

    /// Classifies an internal error for transport-level response mapping.
    fn classify_internal_error(&self, error: &Self::Error) -> InternalErrorClass;
}

/// Parsed form/query parameters used by transport adapters.
#[derive(Debug, Default, Clone)]
pub struct ParsedParams {
    /// Last value for each unique parameter key.
    pub values: HashMap<String, String>,
    /// Whether any argument key was repeated in request input.
    pub has_repeated: bool,
}

/// Parsed list-request state derived from request parameters.
#[derive(Debug, Clone)]
pub struct ParsedListRequest {
    /// Initial or resumed token state.
    pub token: ResumptionToken,
    /// `true` when request was resumed via `resumptionToken`.
    pub resumed: bool,
}

type DatestampFilter = (Option<String>, Option<String>, Option<DatestampGranularity>);

impl ParsedParams {
    /// Merges form/query param maps and preserves repeated-argument detection.
    pub fn merge(&mut self, other: ParsedParams) {
        self.has_repeated = self.has_repeated || other.has_repeated;
        for (key, value) in other.values {
            if self.values.insert(key, value).is_some() {
                self.has_repeated = true;
            }
        }
    }
}

/// Parses URL form-encoded input into [`ParsedParams`].
pub fn parse_form_encoded(input: &str) -> ParsedParams {
    let mut parsed = ParsedParams::default();
    for (key, value) in url::form_urlencoded::parse(input.as_bytes()) {
        if parsed
            .values
            .insert(key.into_owned(), value.into_owned())
            .is_some()
        {
            parsed.has_repeated = true;
        }
    }
    parsed
}

/// Encodes a [`ResumptionToken`] as URL-safe base64 JSON.
pub fn encode_resumption_token(token: ResumptionToken) -> String {
    URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&token).expect("resumption token should serialize into JSON"))
}

/// Decodes a resumption token payload.
///
/// A token of another shape, including one issued before 0.3.0, is a
/// `badResumptionToken`.
pub fn decode_resumption_token(value: &str) -> Result<ResumptionToken, ProtocolError> {
    let bytes = URL_SAFE_NO_PAD.decode(value).map_err(|_| ProtocolError {
        code: "badResumptionToken",
        message: "Invalid resumptionToken".to_string(),
    })?;
    serde_json::from_slice(&bytes).map_err(|_| ProtocolError {
        code: "badResumptionToken",
        message: "Invalid resumptionToken".to_string(),
    })
}

/// Handles one OAI-PMH request using parsed arguments and provider callbacks.
///
/// Returns the verb body XML fragment; transport adapters should wrap it with
/// [`success_document`] or [`error_document`] as appropriate.
pub async fn handle_oai_request<P: OaiProvider>(
    params: &HashMap<String, String>,
    provider: &P,
) -> Result<String, HandlerError<P::Error>> {
    let verb = params
        .get("verb")
        .map(String::as_str)
        .ok_or_else(|| bad_verb("Missing verb parameter"))?;

    match verb {
        "Identify" => {
            require_only(params, &["verb"])?;
            let identify = provider.identify().await?;
            Ok(render_identify(&identify))
        }
        "ListMetadataFormats" => {
            require_only(params, &["verb", "identifier"])?;
            let prefixes = provider
                .list_metadata_formats(params.get("identifier").map(String::as_str))
                .await?;
            if prefixes.is_empty() {
                return Err(ProtocolError {
                    code: "noMetadataFormats",
                    message: "No metadata formats are available for this identifier".to_string(),
                }
                .into());
            }
            Ok(render_list_metadata_formats(&prefixes))
        }
        "ListSets" => {
            if params.contains_key("resumptionToken") {
                return Err(ProtocolError {
                    code: "badResumptionToken",
                    message: "This repository does not support set resumption tokens".to_string(),
                }
                .into());
            }
            require_only(params, &["verb"])?;
            let sets = provider.list_sets().await?;
            Ok(render_list_sets(&sets))
        }
        "GetRecord" => {
            require_only(params, &["verb", "identifier", "metadataPrefix"])?;
            let identifier = params
                .get("identifier")
                .ok_or_else(|| bad_argument("Missing identifier parameter"))?;
            let metadata_prefix = params
                .get("metadataPrefix")
                .ok_or_else(|| bad_argument("Missing metadataPrefix parameter"))?;
            let metadata_prefix = parse_metadata_prefix(metadata_prefix)?;
            let header = provider
                .get_record_header(identifier, metadata_prefix)
                .await?;
            if header.deleted {
                return Ok(render_get_record(&header, ""));
            }
            let metadata = provider
                .get_record_metadata(identifier, metadata_prefix)
                .await?;
            Ok(render_get_record(&header, &metadata))
        }
        "ListIdentifiers" => {
            validate_list_verb(params)?;
            let parsed = parse_list_token(params, true)?;
            let page = list_records(provider, &parsed.token, parsed.resumed).await?;
            if page.records.is_empty() && !parsed.resumed {
                return Err(ProtocolError {
                    code: "noRecordsMatch",
                    message: "The request matched no records".to_string(),
                }
                .into());
            }
            Ok(render_list_identifiers(&page))
        }
        "ListRecords" => {
            validate_list_verb(params)?;
            let parsed = parse_list_token(params, false)?;
            let page = list_records(provider, &parsed.token, parsed.resumed).await?;
            if page.records.is_empty() && !parsed.resumed {
                return Err(ProtocolError {
                    code: "noRecordsMatch",
                    message: "The request matched no records".to_string(),
                }
                .into());
            }
            render_list_records(provider, &page, parsed.token.metadata_prefix).await
        }
        other => Err(HandlerError::Protocol(bad_verb(&format!(
            "Unknown verb {other}"
        )))),
    }
}

async fn list_records<P: OaiProvider>(
    provider: &P,
    token: &ResumptionToken,
    resumed: bool,
) -> Result<RecordPage, HandlerError<P::Error>> {
    let set = token.set.as_deref();
    let bounds = build_datestamp_bounds(token)?;
    let date_filter_active = bounds.is_some();
    let mut records = Vec::new();
    let mut after = token.after.clone();
    let mut exhausted = false;

    while !exhausted && records.len() < LIST_PAGE_LIMIT as usize {
        let batch = provider
            .list_source_batch(
                token.metadata_prefix,
                set,
                bounds.as_ref(),
                after.as_deref(),
                LIST_PAGE_LIMIT,
            )
            .await?;
        let batch_len = batch.len();
        let batch_start = after.clone();
        let mut consumed = 0usize;
        for entry in batch {
            consumed += 1;
            after = Some(provider.list_entry_cursor(&entry));
            let header = provider.list_entry_header(&entry);
            if !matches_datestamp_filter(&header.datestamp, bounds.as_ref()) {
                continue;
            }
            if !header.deleted
                && !provider
                    .list_entry_disseminatable(&entry, token.metadata_prefix)
                    .await?
            {
                continue;
            }
            records.push(header);
            if records.len() == LIST_PAGE_LIMIT as usize {
                break;
            }
        }
        // A short batch that was read to its end is the end of the source.
        // So is a batch that moved the cursor nowhere: a provider that
        // ignores `after` must not keep the request reading for ever.
        exhausted =
            (batch_len < LIST_PAGE_LIMIT as usize && consumed == batch_len) || after == batch_start;
    }

    let has_next_page = !exhausted
        && !records.is_empty()
        && has_more_matching_records(provider, token, after.clone(), bounds.as_ref()).await?;

    let next_token = has_next_page.then(|| {
        encode_resumption_token(ResumptionToken {
            after: after.clone(),
            metadata_prefix: token.metadata_prefix,
            set: token.set.clone(),
            identifiers_only: token.identifiers_only,
            from: token.from.clone(),
            until: token.until.clone(),
            granularity: token.granularity,
            returned_count: token.returned_count.saturating_add(records.len() as i64),
        })
    });

    let complete_list_size =
        if provider.include_complete_list_size(token.metadata_prefix, date_filter_active) {
            Some(
                provider
                    .list_source_count(token.metadata_prefix, set, bounds.as_ref())
                    .await?,
            )
        } else {
            None
        };

    let terminal_resumption_token = resumed && next_token.is_none();
    Ok(RecordPage {
        records,
        cursor: token.returned_count,
        complete_list_size,
        next_token,
        terminal_resumption_token,
    })
}

/// Whether any record that the request selects comes after `after`.
async fn has_more_matching_records<P: OaiProvider>(
    provider: &P,
    token: &ResumptionToken,
    mut after: Option<String>,
    bounds: Option<&DatestampWindow>,
) -> Result<bool, HandlerError<P::Error>> {
    let set = token.set.as_deref();

    loop {
        let batch = provider
            .list_source_batch(
                token.metadata_prefix,
                set,
                bounds,
                after.as_deref(),
                LIST_PAGE_LIMIT,
            )
            .await?;
        let batch_len = batch.len();
        let batch_start = after.clone();

        for entry in batch {
            after = Some(provider.list_entry_cursor(&entry));
            let header = provider.list_entry_header(&entry);
            if !matches_datestamp_filter(&header.datestamp, bounds) {
                continue;
            }
            if header.deleted
                || provider
                    .list_entry_disseminatable(&entry, token.metadata_prefix)
                    .await?
            {
                return Ok(true);
            }
        }
        if batch_len < LIST_PAGE_LIMIT as usize || after == batch_start {
            return Ok(false);
        }
    }
}

fn build_datestamp_bounds(
    token: &ResumptionToken,
) -> Result<Option<DatestampWindow>, ProtocolError> {
    if token.from.is_none() && token.until.is_none() {
        return Ok(None);
    }

    let granularity = token.granularity.ok_or_else(|| ProtocolError {
        code: "badResumptionToken",
        message: "Invalid resumptionToken".to_string(),
    })?;

    let from = token
        .from
        .as_deref()
        .map(|value| parse_datestamp_boundary(value, granularity, true))
        .transpose()?;
    let until = token
        .until
        .as_deref()
        .map(|value| parse_datestamp_boundary(value, granularity, false))
        .transpose()?;

    Ok(Some(DatestampWindow { from, until }))
}

fn parse_datestamp_boundary(
    value: &str,
    granularity: DatestampGranularity,
    is_from: bool,
) -> Result<DateTime<Utc>, ProtocolError> {
    match granularity {
        DatestampGranularity::Day => {
            let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| ProtocolError {
                code: "badResumptionToken",
                message: "Invalid resumptionToken".to_string(),
            })?;
            let canonical = if is_from {
                format!("{date}T00:00:00Z")
            } else {
                format!("{date}T23:59:59Z")
            };
            DateTime::parse_from_rfc3339(&canonical)
                .map(|datetime| datetime.with_timezone(&Utc))
                .map_err(|_| ProtocolError {
                    code: "badResumptionToken",
                    message: "Invalid resumptionToken".to_string(),
                })
        }
        DatestampGranularity::Second => parse_second_datestamp(value).map_err(|_| ProtocolError {
            code: "badResumptionToken",
            message: "Invalid resumptionToken".to_string(),
        }),
    }
}

/// Parses a second-granularity datestamp, `YYYY-MM-DDThh:mm:ssZ`.
///
/// The literal `Z` carries no offset for chrono to read, so the value is
/// parsed as a naive time and taken as UTC, which is what `Z` states.
fn parse_second_datestamp(value: &str) -> chrono::ParseResult<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%SZ").map(|datetime| datetime.and_utc())
}

fn parse_record_datestamp(value: &str) -> Option<DateTime<Utc>> {
    if let Ok(datetime) = DateTime::parse_from_rfc3339(value) {
        return Some(datetime.with_timezone(&Utc));
    }
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return DateTime::parse_from_rfc3339(&format!("{date}T00:00:00Z"))
            .ok()
            .map(|datetime| datetime.with_timezone(&Utc));
    }
    None
}

fn matches_datestamp_filter(datestamp: &str, bounds: Option<&DatestampWindow>) -> bool {
    let Some(bounds) = bounds else {
        return true;
    };
    let Some(datestamp) = parse_record_datestamp(datestamp) else {
        return false;
    };
    if let Some(from) = bounds.from {
        if datestamp < from {
            return false;
        }
    }
    if let Some(until) = bounds.until {
        if datestamp > until {
            return false;
        }
    }
    true
}

fn render_identify(data: &IdentifyData) -> String {
    let mut xml = String::from("<Identify>");
    push_text_element(&mut xml, "repositoryName", &data.repository_name);
    push_text_element(&mut xml, "baseURL", &data.base_url);
    push_text_element(&mut xml, "protocolVersion", "2.0");
    push_text_element(&mut xml, "adminEmail", &data.admin_email);
    push_text_element(&mut xml, "earliestDatestamp", &data.earliest_datestamp);
    push_text_element(&mut xml, "deletedRecord", &data.deleted_record);
    push_text_element(&mut xml, "granularity", &data.granularity);
    for compression in &data.compressions {
        push_text_element(&mut xml, "compression", compression);
    }
    xml.push_str("<description>");
    xml.push_str(
        r#"<oai-identifier xmlns="http://www.openarchives.org/OAI/2.0/oai-identifier" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:schemaLocation="http://www.openarchives.org/OAI/2.0/oai-identifier http://www.openarchives.org/OAI/2.0/oai-identifier.xsd">"#,
    );
    push_text_element(&mut xml, "scheme", &data.identifier_scheme);
    push_text_element(
        &mut xml,
        "repositoryIdentifier",
        &data.repository_identifier,
    );
    push_text_element(&mut xml, "delimiter", &data.identifier_delimiter);
    push_text_element(&mut xml, "sampleIdentifier", &data.sample_identifier);
    xml.push_str("</oai-identifier></description>");
    for description in &data.descriptions {
        xml.push_str("<description>");
        xml.push_str(description);
        xml.push_str("</description>");
    }
    xml.push_str("</Identify>");
    xml
}

fn render_list_metadata_formats(prefixes: &[MetadataPrefix]) -> String {
    let mut xml = String::from("<ListMetadataFormats>");
    for prefix in prefixes {
        xml.push_str("<metadataFormat>");
        push_text_element(&mut xml, "metadataPrefix", prefix.as_str());
        push_text_element(&mut xml, "schema", prefix.schema());
        push_text_element(&mut xml, "metadataNamespace", prefix.namespace());
        xml.push_str("</metadataFormat>");
    }
    xml.push_str("</ListMetadataFormats>");
    xml
}

fn render_list_sets(sets: &[SetRecord]) -> String {
    let mut xml = String::from("<ListSets>");
    for set in sets {
        xml.push_str("<set>");
        push_text_element(&mut xml, "setSpec", &set.spec);
        push_text_element(&mut xml, "setName", &set.name);
        if let Some(description) = &set.description_xml {
            xml.push_str("<setDescription>");
            xml.push_str(description);
            xml.push_str("</setDescription>");
        }
        xml.push_str("</set>");
    }
    xml.push_str("</ListSets>");
    xml
}

fn render_get_record(header: &RecordHeader, metadata: &str) -> String {
    let mut xml = String::from("<GetRecord>");
    xml.push_str(&render_record_xml(header, metadata));
    xml.push_str("</GetRecord>");
    xml
}

fn render_list_identifiers(page: &RecordPage) -> String {
    let mut xml = String::from("<ListIdentifiers>");
    for record in &page.records {
        xml.push_str(&render_header_xml(record));
    }
    if page.terminal_resumption_token {
        xml.push_str("<resumptionToken/>");
    } else if let Some(token) = &page.next_token {
        xml.push_str(&render_resumption_token(
            token,
            page.cursor,
            page.complete_list_size,
        ));
    }
    xml.push_str("</ListIdentifiers>");
    xml
}

async fn render_list_records<P: OaiProvider>(
    provider: &P,
    page: &RecordPage,
    metadata_prefix: MetadataPrefix,
) -> Result<String, HandlerError<P::Error>> {
    let mut xml = String::from("<ListRecords>");
    for record in &page.records {
        if record.deleted {
            xml.push_str(&render_record_xml(record, ""));
            continue;
        }
        let metadata = provider
            .get_record_metadata(&record.identifier, metadata_prefix)
            .await?;
        xml.push_str(&render_record_xml(record, &metadata));
    }
    if page.terminal_resumption_token {
        xml.push_str("<resumptionToken/>");
    } else if let Some(token) = &page.next_token {
        xml.push_str(&render_resumption_token(
            token,
            page.cursor,
            page.complete_list_size,
        ));
    }
    xml.push_str("</ListRecords>");
    Ok(xml)
}

fn render_record_xml(header: &RecordHeader, metadata: &str) -> String {
    let mut xml = String::from("<record>");
    xml.push_str(&render_header_xml(header));
    if header.deleted {
        xml.push_str("</record>");
        return xml;
    }
    xml.push_str("<metadata>");
    xml.push_str(metadata);
    xml.push_str("</metadata>");
    for about in &header.about_xml {
        xml.push_str("<about>");
        xml.push_str(about);
        xml.push_str("</about>");
    }
    xml.push_str("</record>");
    xml
}

fn render_header_xml(header: &RecordHeader) -> String {
    let mut xml = String::from(if header.deleted {
        "<header status=\"deleted\">"
    } else {
        "<header>"
    });
    push_text_element(&mut xml, "identifier", &header.identifier);
    push_text_element(&mut xml, "datestamp", &header.datestamp);
    if !header.set_spec.is_empty() {
        push_text_element(&mut xml, "setSpec", &header.set_spec);
    }
    xml.push_str("</header>");
    xml
}

fn render_resumption_token(token: &str, cursor: i64, complete_list_size: Option<i64>) -> String {
    if let Some(complete_list_size) = complete_list_size {
        format!(
            "<resumptionToken cursor=\"{}\" completeListSize=\"{}\">{}</resumptionToken>",
            cursor,
            complete_list_size,
            xml_escape(token)
        )
    } else {
        format!(
            "<resumptionToken cursor=\"{}\">{}</resumptionToken>",
            cursor,
            xml_escape(token)
        )
    }
}

fn validate_list_verb(params: &HashMap<String, String>) -> Result<(), ProtocolError> {
    require_only(
        params,
        &[
            "verb",
            "metadataPrefix",
            "set",
            "resumptionToken",
            "from",
            "until",
        ],
    )
}

fn parse_list_token(
    params: &HashMap<String, String>,
    identifiers_only: bool,
) -> Result<ParsedListRequest, ProtocolError> {
    if let Some(value) = params.get("resumptionToken") {
        if params.len() != 2 {
            return Err(bad_argument(
                "resumptionToken cannot be combined with other arguments",
            ));
        }
        let mut token = decode_resumption_token(value)?;
        if token.identifiers_only != identifiers_only {
            return Err(ProtocolError {
                code: "badResumptionToken",
                message: "resumptionToken does not match the request verb".to_string(),
            });
        }
        let (from, until, granularity) = parse_datestamp_filter(
            token.from.as_deref(),
            token.until.as_deref(),
            token.granularity,
            true,
        )?;
        token.from = from;
        token.until = until;
        token.granularity = granularity;
        if token.returned_count < 0 {
            return Err(ProtocolError {
                code: "badResumptionToken",
                message: "Invalid resumptionToken".to_string(),
            });
        }
        return Ok(ParsedListRequest {
            token,
            resumed: true,
        });
    }

    let metadata_prefix = params
        .get("metadataPrefix")
        .ok_or_else(|| bad_argument("Missing metadataPrefix parameter"))?;
    let (from, until, granularity) = parse_datestamp_filter(
        params.get("from").map(String::as_str),
        params.get("until").map(String::as_str),
        None,
        false,
    )?;
    Ok(ParsedListRequest {
        token: ResumptionToken {
            after: None,
            metadata_prefix: parse_metadata_prefix(metadata_prefix)?,
            set: params.get("set").cloned(),
            identifiers_only,
            from,
            until,
            granularity,
            returned_count: 0,
        },
        resumed: false,
    })
}

fn parse_datestamp_filter(
    from: Option<&str>,
    until: Option<&str>,
    expected_granularity: Option<DatestampGranularity>,
    is_resumption_token: bool,
) -> Result<DatestampFilter, ProtocolError> {
    let parse_error = |message: &str| {
        if is_resumption_token {
            ProtocolError {
                code: "badResumptionToken",
                message: message.to_string(),
            }
        } else {
            bad_argument(message)
        }
    };

    let from_value = from
        .map(|value| parse_datestamp_value(value, expected_granularity))
        .transpose()
        .map_err(|message| parse_error(&message))?;
    let until_value = until
        .map(|value| parse_datestamp_value(value, expected_granularity))
        .transpose()
        .map_err(|message| parse_error(&message))?;

    let mut granularity = expected_granularity;
    if let Some((value_granularity, _)) = from_value {
        granularity = Some(value_granularity);
    }
    if let Some((value_granularity, _)) = until_value {
        if let Some(existing) = granularity {
            if existing != value_granularity {
                return Err(parse_error(
                    "from and until must use the same datestamp granularity",
                ));
            }
        } else {
            granularity = Some(value_granularity);
        }
    }

    let canonical_from = from_value.map(|(_, value)| value);
    let canonical_until = until_value.map(|(_, value)| value);

    if let (Some(from_value), Some(until_value), Some(granularity)) = (
        canonical_from.as_deref(),
        canonical_until.as_deref(),
        granularity,
    ) {
        let ordered = match granularity {
            DatestampGranularity::Day => from_value <= until_value,
            DatestampGranularity::Second => {
                let from = parse_second_datestamp(from_value)
                    .map_err(|_| parse_error("Invalid from datestamp"))?;
                let until = parse_second_datestamp(until_value)
                    .map_err(|_| parse_error("Invalid until datestamp"))?;
                from <= until
            }
        };
        if !ordered {
            return Err(parse_error(
                "from datestamp must be less than or equal to until",
            ));
        }
    }

    Ok((canonical_from, canonical_until, granularity))
}

fn parse_datestamp_value(
    value: &str,
    expected_granularity: Option<DatestampGranularity>,
) -> Result<(DatestampGranularity, String), String> {
    match expected_granularity {
        Some(DatestampGranularity::Day) => NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .map(|date| {
                (
                    DatestampGranularity::Day,
                    date.format("%Y-%m-%d").to_string(),
                )
            })
            .map_err(|_| "Invalid day datestamp".to_string()),
        Some(DatestampGranularity::Second) => {
            let datetime = parse_second_datestamp(value)
                .map_err(|_| "Invalid second datestamp".to_string())?;
            Ok((
                DatestampGranularity::Second,
                datetime.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            ))
        }
        None => {
            if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
                return Ok((
                    DatestampGranularity::Day,
                    date.format("%Y-%m-%d").to_string(),
                ));
            }
            let datetime =
                parse_second_datestamp(value).map_err(|_| "Invalid datestamp".to_string())?;
            Ok((
                DatestampGranularity::Second,
                datetime.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            ))
        }
    }
}

fn parse_metadata_prefix(value: &str) -> Result<MetadataPrefix, ProtocolError> {
    MetadataPrefix::try_from(value)
}

fn require_only(params: &HashMap<String, String>, allowed: &[&str]) -> Result<(), ProtocolError> {
    if params.keys().all(|key| allowed.contains(&key.as_str())) {
        Ok(())
    } else {
        Err(bad_argument("The request included unsupported arguments"))
    }
}

fn bad_argument(message: &str) -> ProtocolError {
    ProtocolError {
        code: "badArgument",
        message: message.to_string(),
    }
}

fn bad_verb(message: &str) -> ProtocolError {
    ProtocolError {
        code: "badVerb",
        message: message.to_string(),
    }
}

/// Builds a full OAI-PMH success XML envelope for a rendered verb body.
///
/// `body` should contain only the verb-specific inner fragment (for example `<Identify>...</Identify>`).
pub fn success_document(
    repository_url: &str,
    params: &HashMap<String, String>,
    body: &str,
) -> String {
    format!(
        "{}{}<OAI-PMH xmlns=\"http://www.openarchives.org/OAI/2.0/\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:schemaLocation=\"http://www.openarchives.org/OAI/2.0/ http://www.openarchives.org/OAI/2.0/OAI-PMH.xsd\"><responseDate>{}</responseDate>{}{}</OAI-PMH>",
        xml_declaration(),
        stylesheet_pi(),
        response_date(),
        request_element(repository_url, params, true),
        body
    )
}

/// Builds a full OAI-PMH error XML envelope.
///
/// For `badVerb` and `badArgument`, request attributes are omitted as required by OAI-PMH.
pub fn error_document(
    repository_url: &str,
    params: &HashMap<String, String>,
    code: &str,
    message: &str,
) -> String {
    let include_attributes = !matches!(code, "badVerb" | "badArgument");
    format!(
        "{}{}<OAI-PMH xmlns=\"http://www.openarchives.org/OAI/2.0/\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:schemaLocation=\"http://www.openarchives.org/OAI/2.0/ http://www.openarchives.org/OAI/2.0/OAI-PMH.xsd\"><responseDate>{}</responseDate>{}<error code=\"{}\">{}</error></OAI-PMH>",
        xml_declaration(),
        stylesheet_pi(),
        response_date(),
        request_element(repository_url, params, include_attributes),
        xml_escape(code),
        xml_escape(message)
    )
}

fn request_element(
    repository_url: &str,
    params: &HashMap<String, String>,
    include_attributes: bool,
) -> String {
    let mut attrs = params.iter().collect::<Vec<_>>();
    attrs.sort_by_key(|(left, _)| *left);
    let mut element = String::from("<request");
    if include_attributes {
        for (key, value) in attrs {
            element.push(' ');
            element.push_str(key);
            element.push_str("=\"");
            element.push_str(&xml_escape(value));
            element.push('"');
        }
    }
    element.push('>');
    element.push_str(&xml_escape(repository_url));
    element.push_str("</request>");
    element
}

fn response_date() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn xml_declaration() -> &'static str {
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>"
}

fn stylesheet_pi() -> &'static str {
    "\n<?xml-stylesheet type=\"text/xsl\" href=\"/oai2.xsl\"?>\n"
}

fn xml_escape(value: &str) -> String {
    escape(value).into_owned()
}

fn push_text_element(xml: &mut String, name: &str, text: &str) {
    xml.push('<');
    xml.push_str(name);
    xml.push('>');
    xml.push_str(&xml_escape(text));
    xml.push_str("</");
    xml.push_str(name);
    xml.push('>');
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt;

    #[derive(Debug, Clone)]
    struct MockError;

    impl fmt::Display for MockError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "mock error")
        }
    }

    #[derive(Debug, Clone)]
    struct MockEntry {
        /// Place in the source's order; also the entry's cursor.
        rank: usize,
        identifier: String,
        datestamp: String,
        set_spec: String,
        disseminatable: bool,
        metadata: String,
        deleted: bool,
    }

    #[derive(Clone)]
    struct MockProvider {
        entries: std::sync::Arc<std::sync::Mutex<Vec<MockEntry>>>,
        include_complete: bool,
        /// Whether the provider narrows its source to the window itself.
        applies_window: bool,
        batches: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl MockProvider {
        fn source(&self, set: Option<&str>, window: Option<&DatestampWindow>) -> Vec<MockEntry> {
            let window = window.filter(|_| self.applies_window);
            let mut source: Vec<MockEntry> = self
                .entries
                .lock()
                .expect("entries")
                .iter()
                .filter(|entry| set.is_none_or(|set| set == entry.set_spec))
                .filter(|entry| matches_datestamp_filter(&entry.datestamp, window))
                .cloned()
                .collect();
            source.sort_by_key(|entry| entry.rank);
            source
        }
    }

    #[async_trait]
    impl OaiProvider for MockProvider {
        type Error = MockError;
        type ListEntry = MockEntry;

        fn repository_url(&self) -> String {
            "https://example.org/oai".to_string()
        }

        async fn identify(&self) -> Result<IdentifyData, ProviderError<Self::Error>> {
            Ok(IdentifyData {
                repository_name: "Example Repository".to_string(),
                base_url: self.repository_url(),
                admin_email: "support@example.org".to_string(),
                earliest_datestamp: "2024-01-01T00:00:00Z".to_string(),
                deleted_record: "no".to_string(),
                granularity: "YYYY-MM-DDThh:mm:ssZ".to_string(),
                compressions: vec!["gzip".to_string()],
                identifier_scheme: "oai".to_string(),
                repository_identifier: "example.org".to_string(),
                identifier_delimiter: ":".to_string(),
                sample_identifier: "oai:example.org:123".to_string(),
                descriptions: Vec::new(),
            })
        }

        async fn list_metadata_formats(
            &self,
            _identifier: Option<&str>,
        ) -> Result<Vec<MetadataPrefix>, ProviderError<Self::Error>> {
            Ok(vec![MetadataPrefix::OaiDc])
        }

        async fn list_sets(&self) -> Result<Vec<SetRecord>, ProviderError<Self::Error>> {
            Ok(Vec::new())
        }

        async fn get_record_header(
            &self,
            identifier: &str,
            _metadata_prefix: MetadataPrefix,
        ) -> Result<RecordHeader, ProviderError<Self::Error>> {
            let entries = self.entries.lock().expect("entries");
            let entry = entries
                .iter()
                .find(|entry| entry.identifier == identifier)
                .expect("record exists");
            Ok(self.list_entry_header(entry))
        }

        async fn get_record_metadata(
            &self,
            identifier: &str,
            _metadata_prefix: MetadataPrefix,
        ) -> Result<String, ProviderError<Self::Error>> {
            let entries = self.entries.lock().expect("entries");
            let entry = entries
                .iter()
                .find(|entry| entry.identifier == identifier)
                .expect("record exists");
            assert!(!entry.deleted, "metadata requested for a deleted record");
            Ok(entry.metadata.clone())
        }

        async fn list_source_count(
            &self,
            _metadata_prefix: MetadataPrefix,
            set: Option<&str>,
            window: Option<&DatestampWindow>,
        ) -> Result<i64, ProviderError<Self::Error>> {
            Ok(self.source(set, window).len() as i64)
        }

        async fn list_source_batch(
            &self,
            _metadata_prefix: MetadataPrefix,
            set: Option<&str>,
            window: Option<&DatestampWindow>,
            after: Option<&str>,
            limit: i64,
        ) -> Result<Vec<Self::ListEntry>, ProviderError<Self::Error>> {
            self.batches
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // The mock's order is by `rank`, and an entry's cursor is its
            // rank: a position that stays put when other entries move.
            let after = match after {
                None => None,
                Some(after) => Some(after.parse::<usize>().map_err(|_| {
                    ProviderError::Protocol(ProtocolError {
                        code: "badResumptionToken",
                        message: "Invalid resumptionToken".to_string(),
                    })
                })?),
            };
            Ok(self
                .source(set, window)
                .into_iter()
                .filter(|entry| after.is_none_or(|after| entry.rank > after))
                .take(limit.max(0) as usize)
                .collect())
        }

        fn list_entry_cursor(&self, entry: &Self::ListEntry) -> String {
            entry.rank.to_string()
        }

        fn list_entry_header(&self, entry: &Self::ListEntry) -> RecordHeader {
            RecordHeader {
                identifier: entry.identifier.clone(),
                datestamp: entry.datestamp.clone(),
                set_spec: entry.set_spec.clone(),
                about_xml: vec!["<provenance/>".to_string()],
                deleted: entry.deleted,
            }
        }

        async fn list_entry_disseminatable(
            &self,
            entry: &Self::ListEntry,
            _metadata_prefix: MetadataPrefix,
        ) -> Result<bool, ProviderError<Self::Error>> {
            assert!(!entry.deleted, "dissemination asked for a deleted record");
            Ok(entry.disseminatable)
        }

        fn include_complete_list_size(
            &self,
            _metadata_prefix: MetadataPrefix,
            _date_filter_active: bool,
        ) -> bool {
            self.include_complete
        }

        fn classify_internal_error(&self, _error: &Self::Error) -> InternalErrorClass {
            InternalErrorClass::Fatal
        }
    }

    fn mock_provider(entries: Vec<MockEntry>) -> MockProvider {
        MockProvider {
            entries: std::sync::Arc::new(std::sync::Mutex::new(entries)),
            include_complete: true,
            applies_window: false,
            batches: Default::default(),
        }
    }

    fn entry(id: usize, day: usize, disseminatable: bool) -> MockEntry {
        MockEntry {
            rank: id,
            identifier: format!("oai:example.org:{id}"),
            datestamp: format!("2024-01-{day:02}T10:00:00Z"),
            set_spec: "default-set".to_string(),
            disseminatable,
            metadata: "<dc:title>Example</dc:title>".to_string(),
            deleted: false,
        }
    }

    fn deleted_entry(id: usize, day: usize) -> MockEntry {
        MockEntry {
            deleted: true,
            // Not disseminatable: a deleted record is listed all the same.
            ..entry(id, day, false)
        }
    }

    fn request(provider: &MockProvider, pairs: &[(&str, &str)]) -> String {
        let params = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect::<HashMap<_, _>>();
        futures::executor::block_on(handle_oai_request(&params, provider)).expect("response")
    }

    #[test]
    fn get_record_renders_a_deleted_record_as_a_bare_header() {
        let provider = mock_provider(vec![entry(1, 1, true), deleted_entry(2, 2)]);

        let live = request(
            &provider,
            &[
                ("verb", "GetRecord"),
                ("identifier", "oai:example.org:1"),
                ("metadataPrefix", "oai_dc"),
            ],
        );
        assert!(live.contains("<header><identifier>oai:example.org:1</identifier>"));
        assert!(live.contains("<metadata><dc:title>Example</dc:title></metadata>"));
        assert!(live.contains("<about><provenance/></about>"));

        let deleted = request(
            &provider,
            &[
                ("verb", "GetRecord"),
                ("identifier", "oai:example.org:2"),
                ("metadataPrefix", "oai_dc"),
            ],
        );
        assert_eq!(
            deleted,
            "<GetRecord><record><header status=\"deleted\">\
<identifier>oai:example.org:2</identifier>\
<datestamp>2024-01-02T10:00:00Z</datestamp>\
<setSpec>default-set</setSpec>\
</header></record></GetRecord>"
        );
    }

    #[test]
    fn lists_include_deleted_records_without_metadata() {
        let provider = mock_provider(vec![
            entry(1, 1, true),
            deleted_entry(2, 2),
            entry(3, 3, false),
        ]);

        let identifiers = request(
            &provider,
            &[("verb", "ListIdentifiers"), ("metadataPrefix", "oai_dc")],
        );
        assert!(identifiers.contains("<header><identifier>oai:example.org:1</identifier>"));
        assert!(identifiers
            .contains("<header status=\"deleted\"><identifier>oai:example.org:2</identifier>"));
        assert!(!identifiers.contains("oai:example.org:3"));

        let records = request(
            &provider,
            &[("verb", "ListRecords"), ("metadataPrefix", "oai_dc")],
        );
        assert_eq!(records.matches("<record>").count(), 2);
        assert_eq!(records.matches("<metadata>").count(), 1);
        assert_eq!(records.matches("<about>").count(), 1);
        assert!(records.contains(
            "<record><header status=\"deleted\"><identifier>oai:example.org:2</identifier>\
<datestamp>2024-01-02T10:00:00Z</datestamp><setSpec>default-set</setSpec></header></record>"
        ));
    }

    #[test]
    fn deleted_records_follow_the_date_filter_and_pagination() {
        // A deletion is selected by its own datestamp, like any change.
        let provider = mock_provider(vec![entry(1, 1, true), deleted_entry(2, 2)]);
        let from_day_two = request(
            &provider,
            &[
                ("verb", "ListIdentifiers"),
                ("metadataPrefix", "oai_dc"),
                ("from", "2024-01-02"),
            ],
        );
        assert!(!from_day_two.contains("oai:example.org:1"));
        assert!(from_day_two.contains("status=\"deleted\""));

        // A deleted record after a full page still earns a resumption token.
        let mut entries: Vec<_> = (1..=50).map(|index| entry(index, 1, true)).collect();
        entries.push(deleted_entry(51, 2));
        let provider = mock_provider(entries);
        let first = request(
            &provider,
            &[("verb", "ListIdentifiers"), ("metadataPrefix", "oai_dc")],
        );
        let token = extract_resumption_token(&first).expect("token");
        let second = request(
            &provider,
            &[("verb", "ListIdentifiers"), ("resumptionToken", &token)],
        );
        assert!(second.contains("status=\"deleted\""));
        assert!(second.contains("<resumptionToken/>"));
    }

    #[test]
    fn a_window_with_a_time_of_day_is_accepted() {
        // The repository's own granularity, `YYYY-MM-DDThh:mm:ssZ`.
        let provider = mock_provider(vec![
            entry(1, 1, true),
            entry(2, 2, true),
            entry(3, 3, true),
        ]);
        let list = |arguments: &[(&str, &str)]| {
            let mut query = vec![("verb", "ListIdentifiers"), ("metadataPrefix", "oai_dc")];
            query.extend_from_slice(arguments);
            request(&provider, &query)
        };
        let listed = |body: &str| {
            [1, 2, 3].map(|index| body.contains(&format!("<identifier>oai:example.org:{index}<")))
        };

        // Entries are stamped at 10:00:00Z on their day; both bounds are
        // inclusive to the second.
        let exact = list(&[
            ("from", "2024-01-02T10:00:00Z"),
            ("until", "2024-01-02T10:00:00Z"),
        ]);
        assert_eq!(listed(&exact), [false, true, false], "{exact}");
        let after = list(&[("from", "2024-01-02T10:00:01Z")]);
        assert_eq!(listed(&after), [false, false, true], "{after}");
        let before = list(&[("until", "2024-01-02T09:59:59Z")]);
        assert_eq!(listed(&before), [true, false, false], "{before}");

        // Anything but UTC seconds is still refused.
        for invalid in [
            "2024-01-02T10:00:00",
            "2024-01-02T10:00:00+01:00",
            "2024-01-02T10:00Z",
        ] {
            let params = [
                ("verb", "ListIdentifiers"),
                ("metadataPrefix", "oai_dc"),
                ("from", invalid),
            ]
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect::<HashMap<_, _>>();
            let error = futures::executor::block_on(handle_oai_request(&params, &provider))
                .expect_err("refused");
            assert!(
                matches!(&error, HandlerError::Protocol(error) if error.code == "badArgument"),
                "{invalid}"
            );
        }
    }

    #[test]
    fn the_date_range_reaches_the_provider_and_bounds_the_scan() {
        // 500 records on day 1, then 60 on day 2: a harvest of day 2 only.
        let mut entries: Vec<_> = (1..=500).map(|index| entry(index, 1, true)).collect();
        entries.extend((501..=560).map(|index| entry(index, 2, true)));
        let query = [
            ("verb", "ListIdentifiers"),
            ("metadataPrefix", "oai_dc"),
            ("from", "2024-01-02"),
            ("until", "2024-01-02"),
        ];
        let harvest = |provider: &MockProvider| {
            let mut identifiers = Vec::new();
            let mut page = request(provider, &query);
            loop {
                identifiers.extend(
                    page.split("<identifier>")
                        .skip(1)
                        .map(|rest| rest.split('<').next().unwrap().to_string()),
                );
                let Some(token) = extract_resumption_token(&page) else {
                    break;
                };
                page = request(
                    provider,
                    &[("verb", "ListIdentifiers"), ("resumptionToken", &token)],
                );
            }
            identifiers
        };
        let batches =
            |provider: &MockProvider| provider.batches.load(std::sync::atomic::Ordering::SeqCst);

        // A provider that ignores the window still answers correctly, by
        // reading everything.
        let ignoring = mock_provider(entries.clone());
        let expected: Vec<_> = (501..=560)
            .map(|index| format!("oai:example.org:{index}"))
            .collect();
        assert_eq!(harvest(&ignoring), expected);
        assert!(batches(&ignoring) >= 12);

        // One that applies it gives the same answer from the matching rows
        // alone: two batches for the first page and its lookahead, one more
        // for the second page.
        let applying = MockProvider {
            applies_window: true,
            ..mock_provider(entries)
        };
        assert_eq!(harvest(&applying), expected);
        assert_eq!(batches(&applying), 3);

        // Nothing in range: one empty batch says so.
        let nothing = MockProvider {
            applies_window: true,
            ..mock_provider(vec![entry(1, 1, true)])
        };
        let params = query
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect::<HashMap<_, _>>();
        let error = futures::executor::block_on(handle_oai_request(&params, &nothing))
            .expect_err("no records");
        assert!(matches!(
            error,
            HandlerError::Protocol(ProtocolError {
                code: "noRecordsMatch",
                ..
            })
        ));
        assert_eq!(batches(&nothing), 1);
    }

    #[test]
    fn a_harvest_skips_nothing_when_a_delivered_record_changes_between_pages() {
        let identifiers = |page: &str| -> Vec<usize> {
            page.split("<identifier>oai:example.org:")
                .skip(1)
                .map(|rest| rest.split('<').next().unwrap().parse().unwrap())
                .collect()
        };
        // Harvest every page; after the first, record 10 (already delivered)
        // changes: it moves to the end of the source and to day 9.
        let harvest = |provider: &MockProvider, query: &[(&str, &str)]| {
            let mut seen = Vec::new();
            let mut page = request(provider, query);
            let mut first = true;
            loop {
                seen.extend(identifiers(&page));
                if first {
                    first = false;
                    let mut entries = provider.entries.lock().expect("entries");
                    let changed = entries
                        .iter_mut()
                        .find(|entry| entry.rank == 10)
                        .expect("entry 10");
                    changed.rank = 1000;
                    changed.datestamp = "2024-01-09T10:00:00Z".to_string();
                }
                let Some(token) = extract_resumption_token(&page) else {
                    break;
                };
                page = request(
                    provider,
                    &[("verb", "ListIdentifiers"), ("resumptionToken", &token)],
                );
            }
            seen
        };
        let entries = || (1..=120).map(|index| entry(index, 1, true)).collect();

        // No date range: every record once, and the changed one again at its
        // new place. Counting rows would have skipped record 51.
        let provider = mock_provider(entries());
        let mut expected: Vec<usize> = (1..=120).collect();
        expected.push(10);
        assert_eq!(
            harvest(
                &provider,
                &[("verb", "ListIdentifiers"), ("metadataPrefix", "oai_dc")]
            ),
            expected
        );

        // With `until`, the changed record leaves the range, whether the
        // provider applies the window or the core does: nothing else moves.
        for applies_window in [true, false] {
            let provider = MockProvider {
                applies_window,
                ..mock_provider(entries())
            };
            assert_eq!(
                harvest(
                    &provider,
                    &[
                        ("verb", "ListIdentifiers"),
                        ("metadataPrefix", "oai_dc"),
                        ("until", "2024-01-01"),
                    ]
                ),
                (1..=120).collect::<Vec<usize>>(),
                "applies_window: {applies_window}"
            );
        }
    }

    #[test]
    fn a_forged_record_count_does_not_overflow() {
        let provider = mock_provider((1..=120).map(|index| entry(index, 1, true)).collect());
        let token = encode_resumption_token(ResumptionToken {
            after: Some("10".to_string()),
            metadata_prefix: MetadataPrefix::OaiDc,
            set: None,
            identifiers_only: true,
            from: None,
            until: None,
            granularity: None,
            returned_count: i64::MAX,
        });
        let page = request(
            &provider,
            &[("verb", "ListIdentifiers"), ("resumptionToken", &token)],
        );
        assert!(page.contains("<identifier>oai:example.org:11<"));
        let next = extract_resumption_token(&page).expect("token");
        assert_eq!(
            decode_resumption_token(&next).unwrap().returned_count,
            i64::MAX
        );
    }

    #[test]
    fn a_cursor_the_provider_cannot_read_is_a_bad_resumption_token() {
        let provider = mock_provider((1..=60).map(|index| entry(index, 1, true)).collect());
        let token = encode_resumption_token(ResumptionToken {
            after: Some("not-a-rank".to_string()),
            metadata_prefix: MetadataPrefix::OaiDc,
            set: None,
            identifiers_only: true,
            from: None,
            until: None,
            granularity: None,
            returned_count: 50,
        });
        let params = [("verb", "ListIdentifiers"), ("resumptionToken", &token)]
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect::<HashMap<_, _>>();
        let error = futures::executor::block_on(handle_oai_request(&params, &provider))
            .expect_err("refused");
        assert!(
            matches!(&error, HandlerError::Protocol(error) if error.code == "badResumptionToken")
        );
    }

    #[test]
    fn a_day_window_covers_the_whole_of_both_days() {
        let token = ResumptionToken {
            after: None,
            metadata_prefix: MetadataPrefix::OaiDc,
            set: None,
            identifiers_only: true,
            from: Some("2024-01-01".to_string()),
            until: Some("2024-01-02".to_string()),
            granularity: Some(DatestampGranularity::Day),
            returned_count: 0,
        };
        let window = build_datestamp_bounds(&token)
            .expect("bounds")
            .expect("window");
        assert_eq!(
            window.from.unwrap().to_rfc3339(),
            "2024-01-01T00:00:00+00:00"
        );
        assert_eq!(
            window.until.unwrap().to_rfc3339(),
            "2024-01-02T23:59:59+00:00"
        );
    }

    #[test]
    fn a_header_without_a_set_renders_no_set_spec() {
        let header = RecordHeader {
            identifier: "oai:example.org:1".to_string(),
            datestamp: "2024-01-01T00:00:00Z".to_string(),
            ..RecordHeader::default()
        };
        assert_eq!(
            render_header_xml(&header),
            "<header><identifier>oai:example.org:1</identifier>\
<datestamp>2024-01-01T00:00:00Z</datestamp></header>"
        );
    }

    #[test]
    fn parse_form_detects_repeated_arguments() {
        let parsed = parse_form_encoded("verb=Identify&verb=ListRecords");
        assert!(parsed.has_repeated);
        assert_eq!(parsed.values.get("verb"), Some(&"ListRecords".to_string()));
    }

    #[test]
    fn error_document_omits_request_attributes_for_bad_argument() {
        let mut params = HashMap::new();
        params.insert("verb".to_string(), "Identify".to_string());
        params.insert("foo".to_string(), "bar".to_string());
        let xml = error_document("https://example.org/oai", &params, "badArgument", "Invalid");
        assert!(xml.contains("<request>https://example.org/oai</request>"));
    }

    #[test]
    fn resumption_token_round_trip_and_legacy_tokens_are_refused() {
        let token = ResumptionToken {
            after: Some("2024-06-01T10:00:00Z|abc".to_string()),
            metadata_prefix: MetadataPrefix::OaiDc,
            set: Some("test-set".to_string()),
            identifiers_only: true,
            from: Some("2024-01-01".to_string()),
            until: Some("2024-12-31".to_string()),
            granularity: Some(DatestampGranularity::Day),
            returned_count: 50,
        };
        let encoded = encode_resumption_token(token.clone());
        let decoded = decode_resumption_token(&encoded).expect("decode token");
        assert_eq!(decoded, token);

        // A token that counted rows (0.2.x) must not restart or misplace a
        // harvest: it is refused.
        for legacy_json in [
            r#"{"offset":7,"metadata_prefix":"OaiDc","set":null,"identifiers_only":true,"from":null,"until":null,"granularity":null,"scan_offset":7}"#,
            r#"{"offset":50,"metadata_prefix":"OaiDc","set":null,"identifiers_only":true,"from":null,"until":null,"granularity":null,"scan_offset":50,"returned_count":50}"#,
        ] {
            let legacy_encoded = URL_SAFE_NO_PAD.encode(legacy_json.as_bytes());
            let error = decode_resumption_token(&legacy_encoded).expect_err("refused");
            assert_eq!(error.code, "badResumptionToken");
        }
    }

    #[test]
    fn filtered_pagination_uses_cumulative_cursor_and_terminal_token() {
        let entries = (1..=70)
            .map(|index| entry(index, (index % 28) + 1, true))
            .collect();
        let provider = mock_provider(entries);

        let mut params = HashMap::new();
        params.insert("verb".to_string(), "ListIdentifiers".to_string());
        params.insert("metadataPrefix".to_string(), "oai_dc".to_string());

        let first = futures::executor::block_on(handle_oai_request(&params, &provider))
            .expect("first page");
        assert!(first.contains("<resumptionToken cursor=\"0\""));
        let token = extract_resumption_token(&first).expect("first page token");

        let mut resume_params = HashMap::new();
        resume_params.insert("verb".to_string(), "ListIdentifiers".to_string());
        resume_params.insert("resumptionToken".to_string(), token);
        let second = futures::executor::block_on(handle_oai_request(&resume_params, &provider))
            .expect("second page");
        assert!(second.contains("<resumptionToken/>"));
        assert!(!second.contains("noRecordsMatch"));
    }

    #[test]
    fn lookahead_prevents_spurious_next_token_with_date_filter() {
        let mut entries = Vec::new();
        for index in 1..=50 {
            entries.push(entry(index, 1, true));
        }
        for index in 51..=80 {
            entries.push(entry(index, 2, true));
        }

        let provider = mock_provider(entries);
        let mut params = HashMap::new();
        params.insert("verb".to_string(), "ListIdentifiers".to_string());
        params.insert("metadataPrefix".to_string(), "oai_dc".to_string());
        params.insert("from".to_string(), "2024-01-01".to_string());
        params.insert("until".to_string(), "2024-01-01".to_string());

        let response =
            futures::executor::block_on(handle_oai_request(&params, &provider)).expect("response");
        assert!(!response.contains("<resumptionToken cursor=\""));
        assert!(!response.contains("<resumptionToken/>"));
    }

    #[test]
    fn continuation_end_returns_terminal_page_not_no_records_match() {
        let entries = (1..=5)
            .map(|index| entry(index, 1, true))
            .collect::<Vec<_>>();
        let provider = mock_provider(entries);
        let token = encode_resumption_token(ResumptionToken {
            after: Some("5".to_string()),
            metadata_prefix: MetadataPrefix::OaiDc,
            set: None,
            identifiers_only: true,
            from: None,
            until: None,
            granularity: None,
            returned_count: 5,
        });

        let mut params = HashMap::new();
        params.insert("verb".to_string(), "ListIdentifiers".to_string());
        params.insert("resumptionToken".to_string(), token);

        let response = futures::executor::block_on(handle_oai_request(&params, &provider))
            .expect("continuation response");
        assert!(response.contains("<ListIdentifiers><resumptionToken/></ListIdentifiers>"));
        assert!(!response.contains("noRecordsMatch"));
    }

    fn extract_resumption_token(xml: &str) -> Option<String> {
        let token_start = xml.find("<resumptionToken")?;
        let content_start = token_start + xml[token_start..].find('>')? + 1;
        let content_end = content_start + xml[content_start..].find("</resumptionToken>")?;
        let value = xml[content_start..content_end].trim();
        if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        }
    }
}
