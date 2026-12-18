#[cfg(feature = "actix")]
mod app {
    use std::fmt;

    use actix_web::{web, App, HttpServer};
    use async_trait::async_trait;
    use oai_pmh_rs::core::{
        DatestampWindow, IdentifyData, InternalErrorClass, MetadataPrefix, OaiProvider,
        ProtocolError, ProviderError, RecordHeader, SetRecord,
    };
    use oai_pmh_rs::transport::actix::{oai_get, oai_post, AppState};

    #[derive(Debug)]
    pub struct ExampleError(&'static str);

    impl fmt::Display for ExampleError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{}", self.0)
        }
    }

    impl std::error::Error for ExampleError {}

    #[derive(Clone)]
    pub struct ExampleEntry {
        pub identifier: String,
        pub datestamp: String,
        pub set_spec: String,
        pub metadata_xml: String,
        pub disseminatable: bool,
    }

    #[derive(Clone)]
    pub struct ExampleProvider {
        pub entries: Vec<ExampleEntry>,
    }

    #[async_trait]
    impl OaiProvider for ExampleProvider {
        type Error = ExampleError;
        type ListEntry = ExampleEntry;

        fn repository_url(&self) -> String {
            "http://127.0.0.1:8080/".to_string()
        }

        async fn identify(&self) -> Result<IdentifyData, ProviderError<Self::Error>> {
            Ok(IdentifyData {
                repository_name: "Example OAI Repository".to_string(),
                base_url: self.repository_url(),
                admin_email: "support@example.org".to_string(),
                earliest_datestamp: "2024-01-01T00:00:00Z".to_string(),
                deleted_record: "no".to_string(),
                granularity: "YYYY-MM-DDThh:mm:ssZ".to_string(),
                compressions: vec!["gzip".to_string()],
                identifier_scheme: "oai".to_string(),
                repository_identifier: "example.org".to_string(),
                identifier_delimiter: ":".to_string(),
                sample_identifier: "oai:example.org:1".to_string(),
                descriptions: vec![],
            })
        }

        async fn list_metadata_formats(
            &self,
            _identifier: Option<&str>,
        ) -> Result<Vec<MetadataPrefix>, ProviderError<Self::Error>> {
            Ok(vec![MetadataPrefix::OaiDc])
        }

        async fn list_sets(&self) -> Result<Vec<SetRecord>, ProviderError<Self::Error>> {
            Ok(vec![SetRecord {
                spec: "default".to_string(),
                name: "Default".to_string(),
                description_xml: None,
            }])
        }

        async fn get_record_header(
            &self,
            identifier: &str,
            _metadata_prefix: MetadataPrefix,
        ) -> Result<RecordHeader, ProviderError<Self::Error>> {
            let Some(entry) = self
                .entries
                .iter()
                .find(|entry| entry.identifier == identifier)
            else {
                return Err(ProviderError::Protocol(ProtocolError {
                    code: "idDoesNotExist",
                    message: "Identifier not found".to_string(),
                }));
            };
            Ok(self.list_entry_header(entry))
        }

        async fn get_record_metadata(
            &self,
            identifier: &str,
            _metadata_prefix: MetadataPrefix,
        ) -> Result<String, ProviderError<Self::Error>> {
            let Some(entry) = self
                .entries
                .iter()
                .find(|entry| entry.identifier == identifier)
            else {
                return Err(ProviderError::Protocol(ProtocolError {
                    code: "idDoesNotExist",
                    message: "Identifier not found".to_string(),
                }));
            };
            Ok(entry.metadata_xml.clone())
        }

        async fn list_source_count(
            &self,
            _metadata_prefix: MetadataPrefix,
            _set: Option<&str>,
            _window: Option<&DatestampWindow>,
        ) -> Result<i64, ProviderError<Self::Error>> {
            Ok(self.entries.len() as i64)
        }

        async fn list_source_batch(
            &self,
            _metadata_prefix: MetadataPrefix,
            set: Option<&str>,
            _window: Option<&DatestampWindow>,
            after: Option<&str>,
            limit: i64,
        ) -> Result<Vec<Self::ListEntry>, ProviderError<Self::Error>> {
            // The source's order is by identifier, and an entry's cursor is its
            // identifier: "after" then means "identifiers greater than this one".
            let mut source: Vec<_> = self
                .entries
                .iter()
                .filter(|entry| set.map_or(true, |set| entry.set_spec == set))
                .filter(|entry| after.map_or(true, |after| entry.identifier.as_str() > after))
                .cloned()
                .collect();
            source.sort_by(|left, right| left.identifier.cmp(&right.identifier));
            source.truncate(limit.max(0) as usize);
            Ok(source)
        }

        fn list_entry_cursor(&self, entry: &Self::ListEntry) -> String {
            entry.identifier.clone()
        }

        fn list_entry_header(&self, entry: &Self::ListEntry) -> RecordHeader {
            RecordHeader {
                identifier: entry.identifier.clone(),
                datestamp: entry.datestamp.clone(),
                set_spec: entry.set_spec.clone(),
                about_xml: vec![],
                deleted: false,
            }
        }

        async fn list_entry_disseminatable(
            &self,
            entry: &Self::ListEntry,
            _metadata_prefix: MetadataPrefix,
        ) -> Result<bool, ProviderError<Self::Error>> {
            Ok(entry.disseminatable)
        }

        fn classify_internal_error(&self, error: &Self::Error) -> InternalErrorClass {
            if error.0.contains("transient") {
                InternalErrorClass::Transient
            } else {
                InternalErrorClass::Fatal
            }
        }
    }

    #[actix_web::main]
    pub async fn run() -> std::io::Result<()> {
        let provider = ExampleProvider {
            entries: vec![ExampleEntry {
                identifier: "oai:example.org:1".to_string(),
                datestamp: "2024-01-01T00:00:00Z".to_string(),
                set_spec: "default".to_string(),
                metadata_xml: "<oai_dc:dc xmlns:oai_dc=\"http://www.openarchives.org/OAI/2.0/oai_dc/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title>Example</dc:title></oai_dc:dc>".to_string(),
                disseminatable: true,
            }],
        };

        let state = web::Data::new(AppState {
            provider,
            retry_after_seconds: 30,
        });

        HttpServer::new(move || {
            App::new().app_data(state.clone()).service(
                web::resource("/")
                    .route(web::get().to(oai_get::<ExampleProvider>))
                    .route(web::post().to(oai_post::<ExampleProvider>)),
            )
        })
        .bind(("127.0.0.1", 8080))?
        .run()
        .await
    }
}

#[cfg(feature = "actix")]
fn main() -> std::io::Result<()> {
    app::run()
}

#[cfg(not(feature = "actix"))]
fn main() {
    println!("Enable the `actix` feature to run this example.");
}
