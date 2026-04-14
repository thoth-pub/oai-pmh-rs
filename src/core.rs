use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use quick_xml::escape::escape;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError {
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InternalErrorClass {
    Transient,
    Fatal,
}

#[derive(Debug)]
pub enum ProviderError<E> {
    Protocol(ProtocolError),
    Internal(E),
}

#[derive(Debug)]
pub enum HandlerError<E> {
    Protocol(ProtocolError),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetadataPrefix {
    OaiDc,
    OaiOpenaire,
    MarcXml,
}

impl MetadataPrefix {
    pub fn as_str(self) -> &'static str {
        match self {
            MetadataPrefix::OaiDc => "oai_dc",
            MetadataPrefix::OaiOpenaire => "oai_openaire",
            MetadataPrefix::MarcXml => "marcxml",
        }
    }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DatestampGranularity {
    Day,
    Second,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumptionToken {
    pub offset: i64,
    pub metadata_prefix: MetadataPrefix,
    pub set: Option<String>,
    pub identifiers_only: bool,
    pub from: Option<String>,
    pub until: Option<String>,
    pub granularity: Option<DatestampGranularity>,
    pub scan_offset: Option<i64>,
    pub returned_count: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct IdentifyData {
    pub repository_name: String,
    pub base_url: String,
    pub admin_email: String,
    pub earliest_datestamp: String,
    pub deleted_record: String,
    pub granularity: String,
    pub compressions: Vec<String>,
    pub identifier_scheme: String,
    pub repository_identifier: String,
    pub identifier_delimiter: String,
    pub sample_identifier: String,
    pub descriptions: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SetRecord {
    pub spec: String,
    pub name: String,
    pub description_xml: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RecordHeader {
    pub identifier: String,
    pub datestamp: String,
    pub set_spec: String,
    pub about_xml: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct RecordPage {
    pub records: Vec<RecordHeader>,
    pub cursor: i64,
    pub complete_list_size: Option<i64>,
    pub next_token: Option<String>,
    pub terminal_resumption_token: bool,
}

#[async_trait]
pub trait OaiProvider: Clone + Send + Sync + 'static {
    type Error: std::fmt::Display + Send + Sync + 'static;

    fn repository_url(&self) -> String;

    async fn identify(&self) -> Result<IdentifyData, ProviderError<Self::Error>>;

    async fn list_metadata_formats(
        &self,
        identifier: Option<&str>,
    ) -> Result<Vec<MetadataPrefix>, ProviderError<Self::Error>>;

    async fn list_sets(&self) -> Result<Vec<SetRecord>, ProviderError<Self::Error>>;

    async fn get_record_header(
        &self,
        identifier: &str,
        metadata_prefix: MetadataPrefix,
    ) -> Result<RecordHeader, ProviderError<Self::Error>>;

    async fn get_record_metadata(
        &self,
        identifier: &str,
        metadata_prefix: MetadataPrefix,
    ) -> Result<String, ProviderError<Self::Error>>;

    async fn list_records(
        &self,
        token: &ResumptionToken,
        resumed: bool,
    ) -> Result<RecordPage, ProviderError<Self::Error>>;

    fn decode_resumption_token(&self, value: &str) -> Result<ResumptionToken, ProtocolError>;

    fn classify_internal_error(&self, error: &Self::Error) -> InternalErrorClass;
}

#[derive(Debug, Default, Clone)]
pub struct ParsedParams {
    pub values: HashMap<String, String>,
    pub has_repeated: bool,
}

#[derive(Debug, Clone)]
pub struct ParsedListRequest {
    pub token: ResumptionToken,
    pub resumed: bool,
}

type DatestampFilter = (Option<String>, Option<String>, Option<DatestampGranularity>);

impl ParsedParams {
    pub fn merge(&mut self, other: ParsedParams) {
        self.has_repeated = self.has_repeated || other.has_repeated;
        for (key, value) in other.values {
            if self.values.insert(key, value).is_some() {
                self.has_repeated = true;
            }
        }
    }
}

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
            let metadata = provider
                .get_record_metadata(identifier, metadata_prefix)
                .await?;
            Ok(render_get_record(&header, &metadata))
        }
        "ListIdentifiers" => {
            validate_list_verb(params)?;
            let parsed = parse_list_token(provider, params, true)?;
            let page = provider.list_records(&parsed.token, parsed.resumed).await?;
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
            let parsed = parse_list_token(provider, params, false)?;
            let page = provider.list_records(&parsed.token, parsed.resumed).await?;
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
    format!(
        "<header>\
<identifier>{}</identifier>\
<datestamp>{}</datestamp>\
<setSpec>{}</setSpec>\
</header>",
        xml_escape(&header.identifier),
        xml_escape(&header.datestamp),
        xml_escape(&header.set_spec),
    )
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

fn parse_list_token<P: OaiProvider>(
    provider: &P,
    params: &HashMap<String, String>,
    identifiers_only: bool,
) -> Result<ParsedListRequest, ProtocolError> {
    if let Some(value) = params.get("resumptionToken") {
        if params.len() != 2 {
            return Err(bad_argument(
                "resumptionToken cannot be combined with other arguments",
            ));
        }
        let mut token = provider
            .decode_resumption_token(value)
            .map_err(|_| ProtocolError {
                code: "badResumptionToken",
                message: "Invalid resumptionToken".to_string(),
            })?;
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
        if token.scan_offset.is_none() {
            token.scan_offset = Some(token.offset);
        }
        if token.returned_count.is_none() {
            token.returned_count = Some(token.offset);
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
            offset: 0,
            metadata_prefix: parse_metadata_prefix(metadata_prefix)?,
            set: params.get("set").cloned(),
            identifiers_only,
            from,
            until,
            granularity,
            scan_offset: Some(0),
            returned_count: Some(0),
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
                let from = DateTime::parse_from_str(from_value, "%Y-%m-%dT%H:%M:%SZ")
                    .map_err(|_| parse_error("Invalid from datestamp"))?;
                let until = DateTime::parse_from_str(until_value, "%Y-%m-%dT%H:%M:%SZ")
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
            let datetime = DateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%SZ")
                .map_err(|_| "Invalid second datestamp".to_string())?;
            Ok((
                DatestampGranularity::Second,
                datetime
                    .with_timezone(&Utc)
                    .format("%Y-%m-%dT%H:%M:%SZ")
                    .to_string(),
            ))
        }
        None => {
            if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
                return Ok((
                    DatestampGranularity::Day,
                    date.format("%Y-%m-%d").to_string(),
                ));
            }
            let datetime = DateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%SZ")
                .map_err(|_| "Invalid datestamp".to_string())?;
            Ok((
                DatestampGranularity::Second,
                datetime
                    .with_timezone(&Utc)
                    .format("%Y-%m-%dT%H:%M:%SZ")
                    .to_string(),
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
    attrs.sort_by(|(left, _), (right, _)| left.cmp(right));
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
}
