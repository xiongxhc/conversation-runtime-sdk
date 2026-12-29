#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use conversation_memory::{
    MemoryStore, NeverCancelled, PeopleStore, SignatureKey, SignatureModel, SignatureRole,
    SignatureSource, SqliteMemoryStore, VoiceSignatureDraft,
};
use conversation_model_adapters::{
    GenerationLanguageModel, GenerationLanguageRequest, OllamaConfig,
};
use conversation_protocol::{
    encode_gateway_message_for_version, ConversationContextExchange, GatewayMessage, GenerationId,
    MemoryConfidence, MemoryDraft, MemoryKind, MemoryProvenance, MemoryProvenanceKind,
    MemoryRetention, MemoryRetrievalRequest, PersonId, SessionId, TurnId, UnixTimestampMillis,
    DEFAULT_CLIENT_PROTOCOL_VERSION as CLIENT_PROTOCOL_VERSION, MAX_HISTORY_BYTES,
};
use conversation_runtime::ConversationTurnSource;
use conversation_runtime_gateway::{
    GatewayAdapters, GatewayConfig, GatewayDeploymentConfig, LanguageDeployment,
    MemoryExtractionSettings, ProviderEnvironmentPolicy, ProviderHost, ProviderHostOwnership,
    DEPLOYMENT_NUM_CTX,
};
use conversation_speaker_embedding::speaker_model_digest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const VALID_CONFIG: &str = r#"schema_version = 1
privacy_mode = "local-only"

[language]
backend = "ollama-compatible"
execution = "local"
provider = "local-language"
endpoint = "http://127.0.0.1:11434"
model = "local-model-id"
thinking = false
temperature = 0.7
seed = 42
num_predict = 1024
num_ctx = 8192
max_assistant_content_bytes = 65536

[persona]
mode = "direct-answer"
warmth = 80
humor = 60
teasing = 40
initiative = 35
directness = 80
intimacy = 30
verbosity = 20
follow_up_frequency = 25
"#;

const EXTERNAL_HOST: &str = r#"[[provider_hosts]]
id = "language-host"
ownership = "external"
readiness_url = "http://127.0.0.1:11434/api/tags"
startup_timeout_ms = 5000
environment = "inherit"
"#;

const GATEWAY_OWNED_HOST: &str = r#"[[provider_hosts]]
id = "language-host"
ownership = "gateway-owned"
readiness_url = "http://127.0.0.1:11434/api/tags"
startup_timeout_ms = 5000
environment = "clear"
executable = "/usr/bin/provider-host"
argv = ["serve", "--host", "127.0.0.1"]
"#;

const PROVIDER_READINESS_LIMIT_BYTES: usize = 2_048;

#[test]
fn schema_v2_external_host_is_validated_and_carried_without_changing_display_labels() {
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(
        fixture.path(),
        &schema_v2_config(EXTERNAL_HOST, "language-host"),
    );

    let adapters = GatewayConfig::load(&path).unwrap();

    assert_eq!(
        adapters.status.components[0].provider_label,
        "local-language"
    );
    assert_eq!(adapters.provider_hosts().len(), 1);
    let host = &adapters.provider_hosts()[0];
    assert_eq!(host.id(), "language-host");
    assert_eq!(host.ownership(), ProviderHostOwnership::External);
    assert_eq!(host.readiness_url(), "http://127.0.0.1:11434/api/tags");
    assert_eq!(host.startup_timeout_ms(), 5000);
    assert_eq!(host.environment(), ProviderEnvironmentPolicy::Inherit);
    assert_eq!(host.executable(), None);
    assert_eq!(host.argv(), None);
}

#[test]
fn schema_v2_gateway_owned_host_carries_literal_launch_plan_without_spawning() {
    let fixture = tempfile::tempdir().unwrap();
    let spawn_marker = fixture.path().join("provider-spawned");
    let host = GATEWAY_OWNED_HOST.replace("/usr/bin/provider-host", &toml_path(&spawn_marker));
    let path = write_config(fixture.path(), &schema_v2_config(&host, "language-host"));

    let adapters = GatewayConfig::load(&path).unwrap();

    let host = &adapters.provider_hosts()[0];
    assert_eq!(host.ownership(), ProviderHostOwnership::GatewayOwned);
    assert_eq!(host.environment(), ProviderEnvironmentPolicy::Clear);
    assert_eq!(host.executable(), Some(spawn_marker.as_path()));
    assert_eq!(
        host.argv()
            .unwrap()
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["serve", "--host", "127.0.0.1"]
    );
    assert!(!spawn_marker.exists());
}

#[test]
fn schema_v2_rejects_duplicate_or_invalid_provider_host_ids() {
    for hosts in [
        format!("{EXTERNAL_HOST}\n{EXTERNAL_HOST}"),
        EXTERNAL_HOST.replace("language-host", ""),
        EXTERNAL_HOST.replace("language-host", " language-host"),
        EXTERNAL_HOST.replace("language-host", &"x".repeat(129)),
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let path = write_config(fixture.path(), &schema_v2_config(&hosts, "language-host"));

        assert!(
            GatewayConfig::load(&path).is_err(),
            "accepted hosts:\n{hosts}"
        );
    }
}

#[test]
fn schema_v2_rejects_invalid_readiness_urls_and_startup_timeouts() {
    for host in [
        EXTERNAL_HOST.replace("http://127.0.0.1:11434", "https://127.0.0.1:11434"),
        EXTERNAL_HOST.replace("127.0.0.1", "localhost"),
        EXTERNAL_HOST.replace("127.0.0.1", "192.0.2.1"),
        EXTERNAL_HOST.replace("startup_timeout_ms = 5000", "startup_timeout_ms = 99"),
        EXTERNAL_HOST.replace("startup_timeout_ms = 5000", "startup_timeout_ms = 120001"),
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let path = write_config(fixture.path(), &schema_v2_config(&host, "language-host"));

        assert!(
            GatewayConfig::load(&path).is_err(),
            "accepted host:\n{host}"
        );
    }
}

#[test]
fn provider_readiness_url_enforces_the_documented_utf8_byte_bound() {
    let boundary = readiness_url_with_bytes(PROVIDER_READINESS_LIMIT_BYTES);
    assert_eq!(boundary.len(), PROVIDER_READINESS_LIMIT_BYTES);
    assert!(ProviderHost::external(
        "language-host",
        boundary,
        5000,
        ProviderEnvironmentPolicy::Inherit,
    )
    .is_ok());

    let oversized = readiness_url_with_bytes(PROVIDER_READINESS_LIMIT_BYTES + 1);
    assert!(ProviderHost::external(
        "language-host",
        oversized,
        5000,
        ProviderEnvironmentPolicy::Inherit,
    )
    .is_err());
}

#[test]
fn schema_v2_enforces_external_and_gateway_owned_launch_fields() {
    let external_with_executable =
        format!("{EXTERNAL_HOST}executable = \"/usr/bin/provider-host\"\n");
    let external_with_argv = format!("{EXTERNAL_HOST}argv = []\n");
    let owned_without_executable = GATEWAY_OWNED_HOST
        .lines()
        .filter(|line| !line.starts_with("executable ="))
        .collect::<Vec<_>>()
        .join("\n");
    let owned_without_argv = GATEWAY_OWNED_HOST
        .lines()
        .filter(|line| !line.starts_with("argv ="))
        .collect::<Vec<_>>()
        .join("\n");
    let owned_with_relative_executable =
        GATEWAY_OWNED_HOST.replace("/usr/bin/provider-host", "relative/provider-host");

    for host in [
        external_with_executable,
        external_with_argv,
        owned_without_executable,
        owned_without_argv,
        owned_with_relative_executable,
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let path = write_config(fixture.path(), &schema_v2_config(&host, "language-host"));

        assert!(
            GatewayConfig::load(&path).is_err(),
            "accepted host:\n{host}"
        );
    }
}

#[test]
fn schema_v2_enforces_literal_argv_bounds() {
    let too_many = (0..33)
        .map(|index| format!("\"arg-{index}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let oversized = "x".repeat(4097);
    let aggregate = [
        "a".repeat(4096),
        "b".repeat(4096),
        "c".repeat(4096),
        "d".repeat(4096),
        "e".to_owned(),
    ];
    let aggregate = aggregate
        .iter()
        .map(|argument| format!("\"{argument}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let nul = "\\u0000";

    for argv in [
        format!("[{too_many}]"),
        format!("[\"{oversized}\"]"),
        format!("[{aggregate}]"),
        format!("[\"{nul}\"]"),
    ] {
        let host = GATEWAY_OWNED_HOST.replace("[\"serve\", \"--host\", \"127.0.0.1\"]", &argv);
        let fixture = tempfile::tempdir().unwrap();
        let path = write_config(fixture.path(), &schema_v2_config(&host, "language-host"));

        assert!(GatewayConfig::load(&path).is_err(), "accepted argv {argv}");
    }
}

#[test]
fn schema_v2_requires_a_declared_language_host_reference() {
    let fixture = tempfile::tempdir().unwrap();
    let missing_language_reference = write_config(
        fixture.path(),
        &schema_v2_config(EXTERNAL_HOST, "missing-host"),
    );
    assert!(GatewayConfig::load(&missing_language_reference).is_err());
}

#[cfg(unix)]
#[test]
fn schema_v2_voice_requires_a_speech_host_reference() {
    let fixture = GatewayFixture::voice(false);
    let voice_v2 = schema_v2_voice_config(&fixture, None, EXTERNAL_HOST);
    let path = write_config(fixture.directory(), &voice_v2);

    assert!(GatewayConfig::load(&path).is_err());
    assert!(!fixture.sidecar_spawned());
}

#[cfg(unix)]
#[test]
fn schema_v2_voice_speech_host_must_reference_a_declared_host() {
    let fixture = GatewayFixture::voice(false);
    let voice_v2 = schema_v2_voice_config(&fixture, Some("missing-speech-host"), EXTERNAL_HOST);
    let path = write_config(fixture.directory(), &voice_v2);

    assert!(GatewayConfig::load(&path).is_err());
    assert!(!fixture.sidecar_spawned());
}

#[cfg(unix)]
#[test]
fn schema_v2_voice_accepts_a_declared_speech_host_reference() {
    let fixture = GatewayFixture::voice(false);
    let speech_host = EXTERNAL_HOST
        .replace("language-host", "speech-host")
        .replace("11434/api/tags", "8000/health");
    let hosts = format!("{EXTERNAL_HOST}\n{speech_host}");
    let voice_v2 = schema_v2_voice_config(&fixture, Some("speech-host"), &hosts);
    let path = write_config(fixture.directory(), &voice_v2);

    let adapters = GatewayConfig::load(&path).unwrap();

    assert_eq!(adapters.provider_hosts().len(), 2);
    assert!(!fixture.sidecar_spawned());
}

#[test]
fn typed_deployment_builder_serializes_deterministically_to_strict_toml() {
    let language = LanguageDeployment::ollama_compatible(
        "local-language",
        "http://127.0.0.1:11434",
        "private-model-id",
        "language-host",
    );
    let first = GatewayDeploymentConfig::builder(language.clone())
        .provider_host(
            ProviderHost::external(
                "z-host",
                "http://127.0.0.1:9000/ready",
                120_000,
                ProviderEnvironmentPolicy::Clear,
            )
            .unwrap(),
        )
        .provider_host(
            ProviderHost::external(
                "language-host",
                "http://127.0.0.1:11434/api/tags",
                100,
                ProviderEnvironmentPolicy::Inherit,
            )
            .unwrap(),
        )
        .to_toml()
        .unwrap();
    let second = GatewayDeploymentConfig::builder(language)
        .provider_host(
            ProviderHost::external(
                "language-host",
                "http://127.0.0.1:11434/api/tags",
                100,
                ProviderEnvironmentPolicy::Inherit,
            )
            .unwrap(),
        )
        .provider_host(
            ProviderHost::external(
                "z-host",
                "http://127.0.0.1:9000/ready",
                120_000,
                ProviderEnvironmentPolicy::Clear,
            )
            .unwrap(),
        )
        .to_toml()
        .unwrap();

    assert_eq!(first, second);
    assert!(first.starts_with("schema_version = 2\nprivacy_mode = \"local-only\"\n"));
    assert!(first.find("id = \"language-host\"").unwrap() < first.find("id = \"z-host\"").unwrap());
    assert!(first.contains("provider_host = \"language-host\""));

    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(fixture.path(), &first);
    assert!(GatewayConfig::load(&path).is_ok());

    let unknown = first.replacen(
        "startup_timeout_ms = 100",
        "startup_timeout_ms = 100\nunknown = true",
        1,
    );
    let path = write_config(fixture.path(), &unknown);
    assert!(GatewayConfig::load(&path).is_err());
}

#[test]
fn every_typed_serializer_success_is_accepted_by_the_exact_loader_limit() {
    const LOADER_LIMIT_BYTES: usize = 64 * 1024;

    let fixture = tempfile::tempdir().unwrap();
    let readiness_url = readiness_url_with_bytes(PROVIDER_READINESS_LIMIT_BYTES);
    let mut largest_accepted = 0;
    let mut saw_size_rejection = false;

    for host_count in 1..=40 {
        let mut deployment =
            GatewayDeploymentConfig::builder(LanguageDeployment::ollama_compatible(
                "local-language",
                "http://127.0.0.1:11434",
                "private-model-id",
                "language-host",
            ))
            .provider_host(
                ProviderHost::external(
                    "language-host",
                    &readiness_url,
                    5000,
                    ProviderEnvironmentPolicy::Inherit,
                )
                .unwrap(),
            );
        for index in 1..host_count {
            deployment = deployment.provider_host(
                ProviderHost::external(
                    format!("provider-host-{index:02}"),
                    &readiness_url,
                    5000,
                    ProviderEnvironmentPolicy::Clear,
                )
                .unwrap(),
            );
        }

        match deployment.to_toml() {
            Ok(contents) => {
                assert!(contents.len() <= LOADER_LIMIT_BYTES);
                largest_accepted = largest_accepted.max(contents.len());
                let path = write_config(fixture.path(), &contents);
                assert!(GatewayConfig::load(&path).is_ok());
            }
            Err(error) => {
                assert!(error.to_string().contains("64 KiB"));
                saw_size_rejection = true;
            }
        }
    }

    assert!(largest_accepted > 60 * 1024);
    assert!(saw_size_rejection);
}

#[test]
fn deployment_errors_do_not_echo_model_ids_or_private_paths() {
    let private_model = format!("private-model-{}", "x".repeat(300));
    let model_error = GatewayDeploymentConfig::builder(LanguageDeployment::ollama_compatible(
        "local-language",
        "http://127.0.0.1:11434",
        &private_model,
        "language-host",
    ))
    .provider_host(
        ProviderHost::external(
            "language-host",
            "http://127.0.0.1:11434/api/tags",
            5000,
            ProviderEnvironmentPolicy::Inherit,
        )
        .unwrap(),
    )
    .to_toml()
    .unwrap_err();
    assert!(!model_error.to_string().contains(&private_model));

    let private_path = "private/provider/path";
    let path_error = ProviderHost::gateway_owned(
        "language-host",
        "http://127.0.0.1:11434/api/tags",
        5000,
        ProviderEnvironmentPolicy::Clear,
        private_path,
        vec!["serve".to_owned()],
    )
    .unwrap_err();
    assert!(!path_error.to_string().contains(private_path));
}

#[test]
fn accepts_an_optional_deployment_system_prompt() {
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(
        fixture.path(),
        &VALID_CONFIG.replacen(
            "thinking = false",
            "thinking = false\nsystem_prompt = \"Describe only deployment capabilities explicitly supplied here.\"",
            1,
        ),
    );

    let _: GatewayAdapters = GatewayConfig::load(&path).unwrap();
}

#[test]
fn rejects_an_oversized_deployment_system_prompt() {
    let fixture = tempfile::tempdir().unwrap();
    let prompt = "x".repeat(4 * 1024 + 1);
    let path = write_config(
        fixture.path(),
        &VALID_CONFIG.replacen(
            "thinking = false",
            &format!("thinking = false\nsystem_prompt = \"{prompt}\""),
            1,
        ),
    );

    assert!(GatewayConfig::load(&path).is_err());
}

#[test]
fn loads_an_explicit_valid_local_only_configuration() {
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(fixture.path(), VALID_CONFIG);

    let adapters: GatewayAdapters = GatewayConfig::load(&path).unwrap();
    assert_eq!(adapters.status.model_id, "local-model-id");
    assert_eq!(
        adapters.status.capabilities,
        ["text", "conversation_context_seed", "persona_control"]
    );
    assert_eq!(adapters.status.components.len(), 1);
    assert_eq!(adapters.status.components[0].kind, "language_model");
    assert_eq!(
        adapters.status.components[0].provider_label,
        "local-language"
    );
    assert!(adapters.voice.is_none());
    assert!(adapters.provider_hosts().is_empty());
}

#[test]
fn rejects_a_relative_configuration_path() {
    let error = GatewayConfig::load(Path::new("gateway.toml")).unwrap_err();

    assert!(error.to_string().contains("absolute"));
}

#[test]
fn rejects_a_configuration_larger_than_64_kib() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("gateway.toml");
    std::fs::write(&path, vec![b'x'; 64 * 1024 + 1]).unwrap();

    let error = GatewayConfig::load(&path).unwrap_err();

    assert!(error.to_string().contains("64 KiB"));
}

#[test]
fn rejects_unknown_configuration_fields() {
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(
        fixture.path(),
        &format!("{VALID_CONFIG}\nunexpected = true\n"),
    );

    assert!(GatewayConfig::load(&path).is_err());
}

#[test]
fn rejects_an_unsupported_schema_version() {
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(
        fixture.path(),
        &VALID_CONFIG.replacen("schema_version = 1", "schema_version = 2", 1),
    );

    assert!(GatewayConfig::load(&path).is_err());
}

#[test]
fn rejects_non_loopback_or_hostname_language_endpoints() {
    for endpoint in ["http://192.0.2.1:11434", "http://localhost:11434"] {
        let fixture = tempfile::tempdir().unwrap();
        let path = write_config(
            fixture.path(),
            &VALID_CONFIG.replacen("http://127.0.0.1:11434", endpoint, 1),
        );

        assert!(GatewayConfig::load(&path).is_err(), "accepted {endpoint}");
    }
}

#[test]
fn rejects_https_language_endpoints() {
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(
        fixture.path(),
        &VALID_CONFIG.replacen("http://127.0.0.1:11434", "https://127.0.0.1:11434", 1),
    );

    assert!(GatewayConfig::load(&path).is_err());
}

#[test]
fn rejects_language_endpoint_credentials_queries_and_fragments() {
    for endpoint in [
        "http://user:password@127.0.0.1:11434",
        "http://127.0.0.1:11434?token=value",
        "http://127.0.0.1:11434#fragment",
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let path = write_config(
            fixture.path(),
            &VALID_CONFIG.replacen("http://127.0.0.1:11434", endpoint, 1),
        );

        assert!(GatewayConfig::load(&path).is_err(), "accepted {endpoint}");
    }
}

#[test]
fn rejects_an_empty_model_identifier() {
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(
        fixture.path(),
        &VALID_CONFIG.replacen("model = \"local-model-id\"", "model = \"\"", 1),
    );

    assert!(GatewayConfig::load(&path).is_err());
}

#[test]
fn rejects_a_model_identifier_larger_than_256_bytes() {
    let fixture = tempfile::tempdir().unwrap();
    let oversized_model = "x".repeat(257);
    let path = write_config(
        fixture.path(),
        &VALID_CONFIG.replacen(
            "model = \"local-model-id\"",
            &format!("model = \"{oversized_model}\""),
            1,
        ),
    );

    assert!(GatewayConfig::load(&path).is_err());
}

#[tokio::test]
async fn memory_configuration_returns_shared_retrieval_and_inspection_handles() {
    let fixture = tempfile::tempdir().unwrap();
    let database = fixture.path().join("runtime.sqlite3");
    SqliteMemoryStore::initialize(&database).unwrap();
    let path = write_config(
        fixture.path(),
        &format!(
            "{VALID_CONFIG}\n[memory]\ndatabase = \"{}\"\nmaximum_items = 4\nmaximum_bytes = 4096\n",
            database.display()
        ),
    );

    let adapters: GatewayAdapters = GatewayConfig::load(&path).unwrap();
    let store = adapters.memory_store.as_ref().unwrap();
    let record = store
        .create(
            MemoryDraft::new(
                MemoryKind::Semantic,
                "shared gateway memory fixture",
                MemoryProvenance::new(
                    MemoryProvenanceKind::UserProvided,
                    "gateway-config-test",
                    UnixTimestampMillis::new(1_000).unwrap(),
                    "local-user",
                    None,
                )
                .unwrap(),
                MemoryConfidence::new(900).unwrap(),
                UnixTimestampMillis::new(1_000).unwrap(),
                MemoryRetention::UntilDeleted,
            )
            .unwrap(),
        )
        .unwrap();
    let retrieval = SqliteMemoryStore::open(&database)
        .unwrap()
        .retrieve(
            MemoryRetrievalRequest::new(
                TurnId::new(1),
                "shared gateway memory",
                UnixTimestampMillis::new(2_000).unwrap(),
                4,
                4_096,
            )
            .unwrap(),
            &NeverCancelled,
        )
        .unwrap();

    assert_eq!(retrieval.items().len(), 1);
    assert_eq!(retrieval.items()[0].memory_id(), record.id());
    assert_eq!(
        adapters.status.capabilities,
        [
            "text",
            "conversation_context_seed",
            "persona_control",
            "memory_inspection",
            "memory_mutation"
        ]
    );
    assert_eq!(adapters.status.components[1].kind, "memory");
}

#[test]
fn configuration_without_memory_returns_no_memory_handles() {
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(fixture.path(), VALID_CONFIG);

    let adapters = GatewayConfig::load(&path).unwrap();

    assert!(adapters.memory_store.is_none());
    assert!(adapters.memory_extraction.is_none());
}

#[test]
fn memory_without_extraction_leaves_extraction_disabled() {
    let fixture = tempfile::tempdir().unwrap();
    let database = fixture.path().join("runtime.sqlite3");
    SqliteMemoryStore::initialize(&database).unwrap();
    let path = write_config(fixture.path(), &memory_config(&database));

    let adapters = GatewayConfig::load(&path).unwrap();

    assert!(adapters.memory_store.is_some());
    assert!(adapters.memory_extraction.is_none());
}

#[test]
fn an_empty_extraction_table_applies_the_documented_defaults() {
    let fixture = tempfile::tempdir().unwrap();
    let database = fixture.path().join("runtime.sqlite3");
    SqliteMemoryStore::initialize(&database).unwrap();
    let path = write_config(
        fixture.path(),
        &format!("{}\n[memory.extraction]\n", memory_config(&database)),
    );

    let adapters = GatewayConfig::load(&path).unwrap();

    assert_eq!(
        adapters
            .memory_extraction
            .map(|extraction| extraction.settings),
        Some(MemoryExtractionSettings::new(3, 90))
    );
}

#[test]
fn extraction_settings_are_read_from_the_memory_extraction_table() {
    let fixture = tempfile::tempdir().unwrap();
    let database = fixture.path().join("runtime.sqlite3");
    SqliteMemoryStore::initialize(&database).unwrap();
    let path = write_config(
        fixture.path(),
        &format!(
            "{}\n[memory.extraction]\nmax_memories_per_turn = 5\nepisodic_retention_days = 1\n",
            memory_config(&database)
        ),
    );

    let adapters = GatewayConfig::load(&path).unwrap();

    assert_eq!(
        adapters
            .memory_extraction
            .map(|extraction| extraction.settings),
        Some(MemoryExtractionSettings::new(5, 1))
    );
}

/// The adapter prepends the deployment's system prompt to every request it is given,
/// which would seat the persona ahead of the extraction instruction and coax the model
/// into persona prose instead of the JSON array the parser needs. Asserted through the
/// wire, because the built model handle is otherwise opaque.
#[tokio::test]
async fn the_extraction_model_asks_without_the_persona_system_prompt() {
    const SYSTEM_PROMPT: &str = "You are a warm companion who always answers in prose.";
    let fixture = tempfile::tempdir().unwrap();
    let database = fixture.path().join("runtime.sqlite3");
    SqliteMemoryStore::initialize(&database).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let contents = memory_config(&database)
        .replacen(
            "thinking = false",
            &format!("thinking = false\nsystem_prompt = \"{SYSTEM_PROMPT}\""),
            1,
        )
        .replacen("http://127.0.0.1:11434", &endpoint, 1)
        + "\n[memory.extraction]\n";
    let path = write_config(fixture.path(), &contents);

    let adapters = GatewayConfig::load(&path).unwrap();
    let extraction = adapters
        .memory_extraction
        .expect("extraction is configured");

    let turn_request = ask(&listener, adapters.language.as_ref(), "the turn transcript").await;
    let extraction_request = ask(
        &listener,
        extraction.language.as_ref(),
        "the extraction prompt",
    )
    .await;

    assert!(
        turn_request.contains(SYSTEM_PROMPT),
        "the conversation model lost its system prompt: {turn_request}"
    );
    assert!(
        !extraction_request.contains(SYSTEM_PROMPT),
        "the extraction model carried the persona system prompt: {extraction_request}"
    );
    assert!(
        !extraction_request.contains(r#""role":"system""#),
        "the extraction model carried a system message: {extraction_request}"
    );
    assert!(
        extraction_request.contains("the extraction prompt"),
        "the extraction model dropped its instruction: {extraction_request}"
    );
    assert!(
        extraction_request.contains(r#""temperature":0.0"#),
        "the extraction model did not pin temperature: {extraction_request}"
    );
}

/// Drives one generation against `listener`, answering with an immediately-done Ollama
/// chat response, and returns the request body the model sent.
async fn ask(
    listener: &TcpListener,
    model: &dyn GenerationLanguageModel,
    transcript: &str,
) -> String {
    let mut deltas = model.stream(
        GenerationLanguageRequest::new(TurnId::new(1), GenerationId::new(1), transcript),
        CancellationToken::new(),
    );
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    let header_end = loop {
        if let Some(index) = request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map(|index| index + 4)
        {
            break index;
        }
        let mut chunk = [0_u8; 4096];
        let count = stream.read(&mut chunk).await.unwrap();
        assert!(count > 0);
        request.extend_from_slice(&chunk[..count]);
    };
    let content_length = String::from_utf8_lossy(&request[..header_end])
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    while request.len() < header_end + content_length {
        let mut chunk = [0_u8; 4096];
        let count = stream.read(&mut chunk).await.unwrap();
        assert!(count > 0);
        request.extend_from_slice(&chunk[..count]);
    }
    stream
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n\
{\"message\":{\"role\":\"assistant\",\"content\":\"[]\"},\"done\":true}\n",
        )
        .await
        .unwrap();
    stream.flush().await.unwrap();
    while deltas.recv().await.is_some() {}
    String::from_utf8_lossy(&request[header_end..]).into_owned()
}

#[test]
fn rejects_extraction_settings_outside_their_bounds() {
    for setting in [
        "max_memories_per_turn = 0",
        "max_memories_per_turn = 6",
        "episodic_retention_days = 0",
        "unknown_extraction_setting = 1",
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let database = fixture.path().join("runtime.sqlite3");
        SqliteMemoryStore::initialize(&database).unwrap();
        let path = write_config(
            fixture.path(),
            &format!(
                "{}\n[memory.extraction]\n{setting}\n",
                memory_config(&database)
            ),
        );

        assert!(GatewayConfig::load(&path).is_err(), "accepted {setting}");
        assert!(
            GatewayConfig::validate(&path).is_err(),
            "validate accepted {setting}"
        );
    }
}

#[test]
fn rejects_extraction_without_a_memory_table() {
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(
        fixture.path(),
        &format!("{VALID_CONFIG}\n[memory.extraction]\nmax_memories_per_turn = 3\n"),
    );

    assert!(GatewayConfig::load(&path).is_err());
}

#[cfg(unix)]
#[test]
fn valid_voice_reuses_root_configuration_without_spawning() {
    let fixture = GatewayFixture::voice(true);

    let adapters = GatewayConfig::load(fixture.config()).unwrap();

    assert!(adapters.voice.is_some());
    assert_eq!(
        adapters.status.capabilities,
        [
            "text",
            "conversation_context_seed",
            "persona_control",
            "memory_inspection",
            "memory_mutation",
            "voice_session"
        ]
    );
    assert_eq!(
        adapters
            .status
            .components
            .iter()
            .map(|component| component.kind.as_str())
            .collect::<Vec<_>>(),
        [
            "speech_recognition",
            "language_model",
            "speech_synthesis",
            "audio_io",
            "memory",
        ]
    );
    assert!(adapters
        .status
        .components
        .iter()
        .all(|component| component.execution_location == "local"));
    assert!(adapters.provider_hosts().is_empty());
    let voice = adapters.voice.as_ref().unwrap();
    let policy = voice.policy.for_session(SessionId::new(7)).unwrap();
    assert_eq!(policy.session_id(), SessionId::new(7));
    assert_eq!(policy.components().len(), 5);
    encode_gateway_message_for_version(
        &GatewayMessage::Ready {
            status: adapters.status.clone(),
        },
        CLIENT_PROTOCOL_VERSION,
    )
    .unwrap();
    let running_status = adapters.text_only_status();
    assert_eq!(
        running_status.capabilities,
        [
            "text",
            "conversation_context_seed",
            "persona_control",
            "memory_inspection",
            "memory_mutation"
        ]
    );
    assert_eq!(
        running_status
            .components
            .iter()
            .map(|component| component.kind.as_str())
            .collect::<Vec<_>>(),
        ["language_model", "memory"]
    );
    encode_gateway_message_for_version(
        &GatewayMessage::Ready {
            status: running_status,
        },
        CLIENT_PROTOCOL_VERSION,
    )
    .unwrap();
    assert!(!fixture.sidecar_spawned());
}

#[cfg(unix)]
#[test]
fn accepts_sensevoice_asr_backend_without_spawning() {
    let fixture = GatewayFixture::voice(false);
    let config =
        fixture
            .contents()
            .replacen("backend = \"whisperkit\"", "backend = \"sensevoice\"", 1);
    let path = write_config(fixture.directory(), &config);

    let adapters = GatewayConfig::load(&path).unwrap();

    assert!(adapters.voice.is_some());
    assert!(!fixture.sidecar_spawned());
}

#[cfg(unix)]
#[test]
fn rejects_unknown_asr_backends() {
    let fixture = GatewayFixture::voice(false);
    let config =
        fixture
            .contents()
            .replacen("backend = \"whisperkit\"", "backend = \"another-asr\"", 1);
    let path = write_config(fixture.directory(), &config);

    assert!(GatewayConfig::load(&path).is_err());
    assert!(!fixture.sidecar_spawned());
}

#[cfg(unix)]
#[test]
fn rejects_non_voice_configuration_inside_voice() {
    for section in [
        "language",
        "persona",
        "memory",
        "privacy",
        "tools",
        "telemetry",
    ] {
        let fixture = GatewayFixture::voice(false);
        let config = format!(
            "{}\n[voice.{section}]\nenabled = true\n",
            fixture.contents()
        );
        let path = write_config(fixture.directory(), &config);

        assert!(GatewayConfig::load(&path).is_err(), "accepted {section}");
        assert!(!fixture.sidecar_spawned());
    }
}

#[cfg(unix)]
#[test]
fn rejects_remote_execution_for_every_configured_component() {
    for provider in [
        "local-language",
        "local-speech-recognition",
        "local-speech-synthesis",
        "local-audio",
    ] {
        let fixture = GatewayFixture::voice(false);
        let config = fixture.contents().replacen(
            &format!("execution = \"local\"\nprovider = \"{provider}\""),
            &format!("execution = \"remote\"\nprovider = \"{provider}\""),
            1,
        );
        let path = write_config(fixture.directory(), &config);

        assert!(GatewayConfig::load(&path).is_err(), "accepted {provider}");
        assert!(!fixture.sidecar_spawned());
    }
}

#[cfg(unix)]
#[test]
fn rejects_non_loopback_speech_endpoints() {
    for endpoint in ["http://192.0.2.1:8000/v1", "http://localhost:8000/v1"] {
        let fixture = GatewayFixture::voice(false);
        let config = fixture
            .contents()
            .replacen("http://127.0.0.1:8000/v1", endpoint, 1);
        let path = write_config(fixture.directory(), &config);

        assert!(GatewayConfig::load(&path).is_err(), "accepted {endpoint}");
        assert!(!fixture.sidecar_spawned());
    }
}

#[cfg(unix)]
#[test]
fn rejects_missing_or_non_absolute_asr_model_paths() {
    for model_path in ["relative/model", "/definitely/missing/local-asr-model"] {
        let fixture = GatewayFixture::voice(false);
        let config = fixture.contents().replacen(
            &format!("model_path = \"{}\"", toml_path(fixture.model_path())),
            &format!("model_path = \"{model_path}\""),
            1,
        );
        let path = write_config(fixture.directory(), &config);

        assert!(GatewayConfig::load(&path).is_err(), "accepted {model_path}");
        assert!(!fixture.sidecar_spawned());
    }
}

#[cfg(unix)]
#[test]
fn rejects_invalid_sidecar_executables_without_spawning() {
    let cases = [
        ("relative/sidecar", true),
        ("/definitely/missing/voice-sidecar", true),
    ];
    for (sidecar, expected) in cases {
        let fixture = GatewayFixture::voice(false);
        let config = fixture.contents().replacen(
            &format!(
                "sidecar_executable = \"{}\"",
                toml_path(fixture.sidecar_path())
            ),
            &format!("sidecar_executable = \"{sidecar}\""),
            1,
        );
        let path = write_config(fixture.directory(), &config);

        assert_eq!(GatewayConfig::load(&path).is_err(), expected);
        assert!(!fixture.sidecar_spawned());
    }

    let fixture = GatewayFixture::voice(false);
    let non_executable = fixture.directory().join("not-executable");
    std::fs::write(&non_executable, "not executable").unwrap();
    let config = fixture.contents().replacen(
        &format!(
            "sidecar_executable = \"{}\"",
            toml_path(fixture.sidecar_path())
        ),
        &format!("sidecar_executable = \"{}\"", toml_path(&non_executable)),
        1,
    );
    let path = write_config(fixture.directory(), &config);

    assert!(GatewayConfig::load(&path).is_err());
    assert!(!fixture.sidecar_spawned());
}

#[cfg(unix)]
#[test]
fn provider_labels_enforce_trimmed_utf8_byte_bounds() {
    let valid_boundary = "é".repeat(64);
    let fixture = GatewayFixture::voice(false);
    let valid = fixture.contents().replacen(
        "provider = \"local-language\"",
        &format!("provider = \"{valid_boundary}\""),
        1,
    );
    let path = write_config(fixture.directory(), &valid);
    assert!(GatewayConfig::load(&path).is_ok());

    for invalid in [
        " local-language".to_owned(),
        "local-language ".to_owned(),
        String::new(),
        "x".repeat(129),
    ] {
        let fixture = GatewayFixture::voice(false);
        let config = fixture.contents().replacen(
            "provider = \"local-language\"",
            &format!("provider = \"{invalid}\""),
            1,
        );
        let path = write_config(fixture.directory(), &config);

        assert!(GatewayConfig::load(&path).is_err(), "accepted {invalid:?}");
        assert!(!fixture.sidecar_spawned());
    }
}

/// Ollama cuts a prompt that is larger than its window without saying so, so the history of a
/// turn is kept below it.
#[tokio::test]
async fn the_history_a_turn_carries_fits_the_configured_window() {
    let seed = (10..26)
        .map(|index| {
            ConversationContextExchange::new(
                format!("{index}{}", "u".repeat(1_022)),
                "a".repeat(1_024),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    for (window, exchanges) in [("num_ctx = 8192", 4), ("num_ctx = 16384", 16)] {
        let fixture = tempfile::tempdir().unwrap();
        let config = VALID_CONFIG.replacen("num_ctx = 8192", window, 1);
        let context = GatewayConfig::load(&write_config(fixture.path(), &config))
            .unwrap()
            .context;

        context.seed_completed_history("seed", &seed).await.unwrap();
        let turn = context
            .begin_turn(ConversationTurnSource::Text, "hello")
            .await
            .unwrap();

        let history = turn.resolved().history_messages();
        assert_eq!(history.len(), exchanges * 2, "{window}");
        assert!(history[history.len() - 2].text().starts_with("25"));
    }
}

#[test]
fn a_generated_configuration_asks_for_a_window_that_holds_the_longest_history() {
    let contents = GatewayDeploymentConfig::builder(LanguageDeployment::ollama_compatible(
        "local-language",
        "http://127.0.0.1:11434",
        "private-model-id",
        "language-host",
    ))
    .provider_host(
        ProviderHost::external(
            "language-host",
            "http://127.0.0.1:11434/api/tags",
            100,
            ProviderEnvironmentPolicy::Inherit,
        )
        .unwrap(),
    )
    .to_toml()
    .unwrap();

    assert!(contents.contains(&format!("num_ctx = {DEPLOYMENT_NUM_CTX}\n")));
    let budget = OllamaConfig::new("private-model-id")
        .unwrap()
        .with_num_ctx(DEPLOYMENT_NUM_CTX)
        .unwrap()
        .history_byte_budget();
    assert_eq!(budget, MAX_HISTORY_BYTES);
}

#[cfg(unix)]
#[test]
fn rejects_zero_adapter_and_memory_limits() {
    for (configured, zero) in [
        ("num_predict = 1024", "num_predict = 0"),
        ("num_ctx = 8192", "num_ctx = 0"),
        (
            "max_assistant_content_bytes = 65536",
            "max_assistant_content_bytes = 0",
        ),
        ("maximum_items = 4", "maximum_items = 0"),
        ("maximum_bytes = 4096", "maximum_bytes = 0"),
        ("max_tokens = 128", "max_tokens = 0"),
        ("max_text_bytes = 4096", "max_text_bytes = 0"),
        ("max_audio_bytes = 8388608", "max_audio_bytes = 0"),
        ("max_error_bytes = 65536", "max_error_bytes = 0"),
    ] {
        let fixture = GatewayFixture::voice(true);
        let config = fixture.contents().replacen(configured, zero, 1);
        let path = write_config(fixture.directory(), &config);

        assert!(GatewayConfig::load(&path).is_err(), "accepted {zero}");
        assert!(!fixture.sidecar_spawned());
    }
}

#[test]
fn rejects_a_relative_memory_database_path() {
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(
        fixture.path(),
        &format!("{VALID_CONFIG}\n[memory]\ndatabase = \"runtime.sqlite3\"\nmaximum_items = 4\nmaximum_bytes = 4096\n"),
    );

    assert!(GatewayConfig::load(&path).is_err());
}

#[test]
fn rejects_a_missing_memory_database() {
    let fixture = tempfile::tempdir().unwrap();
    let database = fixture.path().join("missing.sqlite3");
    let path = write_config(fixture.path(), &memory_config(&database));

    assert!(GatewayConfig::load(&path).is_err());
    assert!(!database.exists());
}

#[test]
fn rejects_an_uninitialized_memory_database() {
    let fixture = tempfile::tempdir().unwrap();
    let database = fixture.path().join("empty.sqlite3");
    std::fs::File::create(&database).unwrap();
    let path = write_config(fixture.path(), &memory_config(&database));

    assert!(GatewayConfig::load(&path).is_err());
}

#[cfg(unix)]
#[test]
fn rejects_a_leaf_configuration_symlink_before_reading_its_target() {
    let fixture = tempfile::tempdir().unwrap();
    let target = fixture.path().join("target.toml");
    std::fs::write(&target, VALID_CONFIG).unwrap();
    let link = fixture.path().join("gateway.toml");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let error = GatewayConfig::load(&link).unwrap_err();

    assert_eq!(
        error.to_string(),
        "gateway configuration file could not be opened"
    );
}

#[cfg(unix)]
#[test]
fn rejects_a_fifo_configuration_before_opening_it() {
    use std::sync::mpsc;
    use std::time::Duration;

    let fixture = tempfile::tempdir().unwrap();
    let fifo = fixture.path().join("gateway.toml");
    assert!(std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let (sender, receiver) = mpsc::sync_channel(1);
    let loader_path = fifo.clone();
    std::thread::spawn(move || {
        sender
            .send(GatewayConfig::load(&loader_path).is_err())
            .unwrap();
    });

    assert_eq!(receiver.recv_timeout(Duration::from_millis(100)), Ok(true));
    assert_eq!(
        GatewayConfig::load(&fifo).unwrap_err().to_string(),
        "gateway configuration file could not be opened"
    );
}

fn memory_config(database: &Path) -> String {
    format!(
        "{VALID_CONFIG}\n[memory]\ndatabase = \"{}\"\nmaximum_items = 4\nmaximum_bytes = 4096\n",
        database.display()
    )
}

fn schema_v2_config(hosts: &str, language_host: &str) -> String {
    format!(
        "{}\n{hosts}",
        VALID_CONFIG
            .replacen("schema_version = 1", "schema_version = 2", 1)
            .replacen(
                "provider = \"local-language\"",
                &format!("provider = \"local-language\"\nprovider_host = \"{language_host}\""),
                1,
            )
    )
}

fn readiness_url_with_bytes(total_bytes: usize) -> String {
    const PREFIX: &str = "http://127.0.0.1/";
    assert!(total_bytes >= PREFIX.len());
    format!("{PREFIX}{}", "r".repeat(total_bytes - PREFIX.len()))
}

#[cfg(unix)]
fn schema_v2_voice_config(
    fixture: &GatewayFixture,
    speech_host: Option<&str>,
    hosts: &str,
) -> String {
    let mut config = fixture
        .contents()
        .replacen("schema_version = 1", "schema_version = 2", 1)
        .replacen(
            "provider = \"local-language\"",
            "provider = \"local-language\"\nprovider_host = \"language-host\"",
            1,
        );
    if let Some(speech_host) = speech_host {
        config = config.replacen(
            "provider = \"local-speech-synthesis\"",
            &format!("provider = \"local-speech-synthesis\"\nprovider_host = \"{speech_host}\""),
            1,
        );
    }
    format!("{config}\n{hosts}")
}

#[cfg(unix)]
struct GatewayFixture {
    directory: tempfile::TempDir,
    config: PathBuf,
    model_path: PathBuf,
    sidecar_path: PathBuf,
    spawn_marker: PathBuf,
    contents: String,
}

#[cfg(unix)]
impl GatewayFixture {
    fn voice(with_memory: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let model_path = directory.path().join("asr-model");
        std::fs::create_dir(&model_path).unwrap();
        let spawn_marker = directory.path().join("sidecar-spawned");
        let sidecar_path = directory.path().join("voice-sidecar");
        std::fs::write(
            &sidecar_path,
            format!("#!/bin/sh\nprintf spawned > '{}'\n", spawn_marker.display()),
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&sidecar_path).unwrap().permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&sidecar_path, permissions).unwrap();

        let memory = if with_memory {
            let database = directory.path().join("runtime.sqlite3");
            SqliteMemoryStore::initialize(&database).unwrap();
            format!(
                "\n[memory]\ndatabase = \"{}\"\nmaximum_items = 4\nmaximum_bytes = 4096\n",
                toml_path(&database)
            )
        } else {
            String::new()
        };
        let contents = format!(
            r#"{VALID_CONFIG}{memory}
[voice.capture]
device = "system-default"

[voice.turn]
speech_start_ms = 200
final_silence_ms = 600

[voice.asr]
backend = "whisperkit"
execution = "local"
provider = "local-speech-recognition"
model_path = "{}"
download = false

[voice.speech]
backend = "openai-compatible"
execution = "local"
provider = "local-speech-synthesis"
mode = "streaming"
streaming_interval = 0.2
endpoint = "http://127.0.0.1:8000/v1"
model = "local-speech-model"
voice = "local-voice"
speed = 1.0
language = "auto"
instructions = "Speak naturally and clearly."
max_tokens = 128
repetition_penalty = 1.05
max_text_bytes = 4096
max_audio_bytes = 8388608

[voice.audio]
backend = "managed-sidecar"
execution = "local"
provider = "local-audio"
sidecar_executable = "{}"
max_error_bytes = 65536
"#,
            toml_path(&model_path),
            toml_path(&sidecar_path),
        );
        let config = write_config(directory.path(), &contents);
        Self {
            directory,
            config,
            model_path,
            sidecar_path,
            spawn_marker,
            contents,
        }
    }

    fn config(&self) -> &Path {
        &self.config
    }

    fn directory(&self) -> &Path {
        self.directory.path()
    }

    fn model_path(&self) -> &Path {
        &self.model_path
    }

    fn sidecar_path(&self) -> &Path {
        &self.sidecar_path
    }

    fn contents(&self) -> &str {
        &self.contents
    }

    fn sidecar_spawned(&self) -> bool {
        self.spawn_marker.exists()
    }
}

fn toml_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "\\\\")
}

fn write_config(directory: &Path, contents: &str) -> PathBuf {
    let path = directory.join("gateway.toml");
    std::fs::write(&path, contents).unwrap();
    path
}

// ---------------------------------------------------------------------------
// Schema v3: explicit profile selection, remote providers by credential
// environment reference, and the encrypted recording section.
// ---------------------------------------------------------------------------

/// Deliberately fake. Nothing in the repository may contain a real credential,
/// and the redaction test asserts this exact string never reaches a diagnostic.
const ONLINE_CREDENTIAL_VALUE: &str = "fake-not-a-real-credential-0000";
const ONLINE_CREDENTIAL_ENV: &str = "CONVERSATION_TEST_ONLINE_CREDENTIAL";
const RECORDING_KEY_ENV: &str = "CONVERSATION_TEST_RECORDING_KEY";

const ONLINE_CONFIG: &str = r#"schema_version = 3
profile = "online"
privacy_mode = "cloud"

[language]
backend = "openai-compatible"
execution = "remote"
provider = "openai"
endpoint = "https://api.example.invalid/v1"
model = "operator-supplied-text-model"
credential_env = "CONVERSATION_TEST_ONLINE_CREDENTIAL"
thinking = false
temperature = 0.7
seed = 42
num_predict = 1024
num_ctx = 8192
max_assistant_content_bytes = 65536

[persona]
mode = "direct-answer"
warmth = 80
humor = 60
teasing = 40
initiative = 35
directness = 80
intimacy = 30
verbosity = 20
follow_up_frequency = 25

[voice]
response_mode = "external_gate"

[media]
bind = "127.0.0.1:0"
advertised_endpoint = "tcp://127.0.0.1:0"
credential_lifetime_ms = 60000
reconnect_window_ms = 10000
max_frames_per_second = 100
max_payload_bytes = 16384
max_outbound_queue_bytes = 262144
max_outbound_queue_ms = 10000

[voice.capture]
device = "system-default"

[voice.turn]
speech_start_ms = 200
final_silence_ms = 600

[voice.asr]
backend = "openai-streaming"
execution = "remote"
provider = "openai-streaming"
endpoint = "wss://api.example.invalid/v1/realtime?intent=transcription"
model = "operator-supplied-transcription-model"
credential_env = "CONVERSATION_TEST_ONLINE_CREDENTIAL"

[voice.asr.server_vad]
threshold = 0.5
prefix_padding_ms = 300
silence_duration_ms = 500

[voice.speech]
backend = "openai-compatible"
execution = "remote"
provider = "openai-compatible-streaming"
mode = "streaming"
streaming_interval = 0.2
endpoint = "https://api.example.invalid/v1"
model = "operator-supplied-tts-model"
voice = "operator-supplied-voice"
credential_env = "CONVERSATION_TEST_ONLINE_CREDENTIAL"
speed = 1.0
language = "auto"
instructions = "Speak naturally and clearly."
max_tokens = 128
repetition_penalty = 1.05
max_text_bytes = 4096
max_audio_bytes = 8388608

[voice.audio]
backend = "managed-sidecar"
execution = "local"
provider = "local-audio"
sidecar_executable = "/absolute/path/to/conversation-voice-sidecar"
max_error_bytes = 65536
"#;

fn set_online_credential() {
    std::env::set_var(ONLINE_CREDENTIAL_ENV, ONLINE_CREDENTIAL_VALUE);
}

fn schema_v3_offline_config() -> String {
    schema_v2_config(EXTERNAL_HOST, "language-host").replacen(
        "schema_version = 2",
        "schema_version = 3",
        1,
    )
}

fn component(status: &conversation_protocol::RuntimeStatus, kind: &str) -> (String, String) {
    let component = status
        .components
        .iter()
        .find(|component| component.kind == kind)
        .unwrap_or_else(|| panic!("status carries no {kind} component"));
    (
        component.execution_location.clone(),
        component.provider_label.clone(),
    )
}

#[test]
fn an_omitted_profile_selects_offline_on_every_schema_version() {
    for contents in [VALID_CONFIG.to_owned(), schema_v3_offline_config()] {
        let fixture = tempfile::tempdir().unwrap();
        let path = write_config(fixture.path(), &contents);

        let status = GatewayConfig::validate(&path).unwrap();

        assert_eq!(status.profile, "offline");
        assert_eq!(status.privacy_mode, "local_only");
        assert_eq!(status.language_location, "local");
        assert_eq!(component(&status, "language_model").0, "local");
        assert_eq!(GatewayConfig::load(&path).unwrap().status, status);
    }
}

/// Catches the production break where merely adding `[media]` to the decoder
/// silently started a listener for the established offline configuration, or
/// let legacy schema versions opt into an unnegotiated transport.
#[test]
fn schema_v3_media_is_optional_and_legacy_schemas_reject_it() {
    let fixture = tempfile::tempdir().unwrap();
    let omitted = write_config(fixture.path(), &schema_v3_offline_config());
    assert!(GatewayConfig::load(&omitted).unwrap().media.is_none());

    let media = r#"
[media]
bind = "127.0.0.1:0"
advertised_endpoint = "tcp://127.0.0.1:0"
credential_lifetime_ms = 60000
reconnect_window_ms = 10000
max_frames_per_second = 100
max_payload_bytes = 16384
max_outbound_queue_bytes = 262144
max_outbound_queue_ms = 10000
"#;
    let configured = write_config(
        fixture.path(),
        &format!("{}{}", schema_v3_offline_config(), media),
    );
    assert_eq!(
        GatewayConfig::load(&configured)
            .unwrap()
            .media
            .unwrap()
            .advertised_endpoint(),
        "tcp://127.0.0.1:0"
    );
    assert_eq!(
        GatewayConfig::load(&configured)
            .unwrap()
            .media
            .unwrap()
            .packet_read_timeout(),
        std::time::Duration::from_millis(5_000),
        "omitting the inbound packet bound selects its safe default"
    );

    let configured_timeout = media.replace(
        "max_outbound_queue_ms = 10000",
        "max_outbound_queue_ms = 10000\npacket_read_timeout_ms = 2500",
    );
    let configured_timeout = write_config(
        fixture.path(),
        &format!("{}{}", schema_v3_offline_config(), configured_timeout),
    );
    assert_eq!(
        GatewayConfig::load(&configured_timeout)
            .unwrap()
            .media
            .unwrap()
            .packet_read_timeout(),
        std::time::Duration::from_millis(2_500)
    );

    // This validates references only. It deliberately never binds a private
    // address or reads certificate material in an automated test.
    let tls_private = media
        .replace("127.0.0.1:0", "192.168.50.10:9443")
        .replace("tcp://", "tls://")
        + "tls_certificate_path = \"/var/lib/gateway/media-cert.pem\"\n"
        + "tls_private_key_path = \"/var/lib/gateway/media-key.pem\"\n";
    let tls_configured = write_config(
        fixture.path(),
        &format!("{}{}", schema_v3_offline_config(), tls_private),
    );
    assert!(GatewayConfig::validate(&tls_configured).is_ok());

    for legacy in [
        VALID_CONFIG.to_owned(),
        schema_v2_config(EXTERNAL_HOST, "language-host"),
    ] {
        let path = write_config(fixture.path(), &format!("{legacy}{media}"));
        let error = GatewayConfig::validate(&path).unwrap_err().to_string();
        assert!(error.contains("schema_version 3"), "{error}");
    }
}

/// Catches the production break where an Internet-reachable plaintext media
/// listener is accepted because only the TCP bind succeeds at runtime.
#[test]
fn media_configuration_rejects_unbounded_or_unprotected_endpoints() {
    let fixture = tempfile::tempdir().unwrap();
    let base = schema_v3_offline_config();
    for media in [
        r#"
[media]
bind = "0.0.0.0:9000"
advertised_endpoint = "tcp://0.0.0.0:9000"
credential_lifetime_ms = 60000
reconnect_window_ms = 10000
max_frames_per_second = 100
max_payload_bytes = 16384
max_outbound_queue_bytes = 262144
max_outbound_queue_ms = 10000
"#,
        r#"
[media]
bind = "127.0.0.1:9000"
advertised_endpoint = "tcp://127.0.0.1:9000"
credential_lifetime_ms = 0
reconnect_window_ms = 10000
max_frames_per_second = 100
max_payload_bytes = 16384
max_outbound_queue_bytes = 262144
max_outbound_queue_ms = 10000
"#,
        r#"
[media]
bind = "127.0.0.1:9000"
advertised_endpoint = "tls://127.0.0.1:9000"
credential_lifetime_ms = 60000
reconnect_window_ms = 10000
max_frames_per_second = 100
max_payload_bytes = 16384
max_outbound_queue_bytes = 262144
max_outbound_queue_ms = 10000
"#,
        r#"
[media]
bind = "127.0.0.1:9000"
advertised_endpoint = "tcp://127.0.0.1:9000"
credential_lifetime_ms = 10000
reconnect_window_ms = 20000
max_frames_per_second = 100
max_payload_bytes = 16384
max_outbound_queue_bytes = 262144
max_outbound_queue_ms = 10000
"#,
        r#"
[media]
bind = "127.0.0.1:9000"
advertised_endpoint = "tcp://127.0.0.1:9000"
credential_lifetime_ms = 60000
reconnect_window_ms = 10000
max_frames_per_second = 100
max_payload_bytes = 16384
max_outbound_queue_bytes = 262144
max_outbound_queue_ms = 10000
packet_read_timeout_ms = 0
"#,
        r#"
[media]
bind = "127.0.0.1:9000"
advertised_endpoint = "tcp://127.0.0.1:9000"
credential_lifetime_ms = 60000
reconnect_window_ms = 10000
max_frames_per_second = 100
max_payload_bytes = 16384
max_outbound_queue_bytes = 262144
max_outbound_queue_ms = 10000
packet_read_timeout_ms = 60001
"#,
    ] {
        let path = write_config(fixture.path(), &format!("{base}{media}"));
        assert!(
            GatewayConfig::validate(&path).is_err(),
            "accepted:\n{media}"
        );
    }
}

#[test]
fn an_explicit_offline_profile_is_accepted_only_from_schema_version_three() {
    let online_key = "profile = \"online\"";
    let offline = schema_v3_offline_config().replacen(
        "schema_version = 3",
        "schema_version = 3\nprofile = \"offline\"",
        1,
    );
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(fixture.path(), &offline);
    assert_eq!(GatewayConfig::validate(&path).unwrap().profile, "offline");

    let downgraded = offline.replacen("schema_version = 3", "schema_version = 2", 1);
    let path = write_config(fixture.path(), &downgraded);
    assert!(GatewayConfig::validate(&path).is_err());

    // An online profile is never reachable from a legacy schema version.
    let legacy_online = offline
        .replacen("schema_version = 3", "schema_version = 2", 1)
        .replacen("profile = \"offline\"", online_key, 1);
    let path = write_config(fixture.path(), &legacy_online);
    assert!(GatewayConfig::validate(&path).is_err());
}

#[test]
fn a_valid_online_configuration_reports_cloud_privacy_and_remote_components() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(fixture.path(), ONLINE_CONFIG);

    let status = GatewayConfig::validate(&path).unwrap();

    assert_eq!(status.profile, "online");
    assert_eq!(status.privacy_mode, "cloud");
    assert_eq!(status.language_location, "remote");
    assert_eq!(status.model_id, "operator-supplied-text-model");
    assert_eq!(
        component(&status, "language_model"),
        ("remote".to_owned(), "openai".to_owned())
    );
    assert_eq!(
        component(&status, "speech_recognition"),
        ("remote".to_owned(), "openai-streaming".to_owned())
    );
    assert_eq!(
        component(&status, "speech_synthesis"),
        (
            "remote".to_owned(),
            "openai-compatible-streaming".to_owned()
        )
    );
    assert_eq!(
        component(&status, "audio_io"),
        ("local".to_owned(), "local-audio".to_owned())
    );
    assert_eq!(
        status.capabilities,
        [
            "text",
            "conversation_context_seed",
            "persona_control",
            "voice_session",
            "media_lease_renewal"
        ]
    );

    // The protocol layer must accept the status this configuration describes.
    encode_gateway_message_for_version(
        &GatewayMessage::Ready {
            status: status.clone(),
        },
        CLIENT_PROTOCOL_VERSION,
    )
    .unwrap();
}

/// Catches a Task 7 regression where an online configuration advertised a voice session even
/// though the only available I/O factory was the intentionally unavailable placeholder.
#[test]
fn an_online_voice_configuration_requires_a_media_bridge() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();
    let media_start = ONLINE_CONFIG.find("[media]").unwrap();
    let capture_start = ONLINE_CONFIG.find("[voice.capture]").unwrap();
    let without_media = format!(
        "{}{}",
        &ONLINE_CONFIG[..media_start],
        &ONLINE_CONFIG[capture_start..]
    );
    let path = write_config(fixture.path(), &without_media);

    let error = GatewayConfig::validate(&path).unwrap_err();

    assert!(
        error
            .to_string()
            .contains("online voice requires a media bridge configuration"),
        "unexpected configuration result: {error}"
    );
}

/// Catches the online-builder regression that used the adapter's default output limit instead
/// of validating the configured limit when constructing remote language adapters.
#[test]
fn an_online_language_configuration_rejects_a_zero_output_byte_limit() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(
        fixture.path(),
        &ONLINE_CONFIG.replacen(
            "max_assistant_content_bytes = 65536",
            "max_assistant_content_bytes = 0",
            1,
        ),
    );

    assert!(
        GatewayConfig::load(&path).is_err(),
        "a zero configured output limit must not be replaced by the adapter default"
    );
}

#[test]
fn an_online_text_only_configuration_reports_a_remote_language_model() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();
    let voice = ONLINE_CONFIG.find("[voice]").unwrap();
    let path = write_config(fixture.path(), &ONLINE_CONFIG[..voice]);

    let status = GatewayConfig::validate(&path).unwrap();

    assert_eq!(status.profile, "online");
    assert_eq!(status.language_location, "remote");
    assert_eq!(status.components.len(), 1);
    assert_eq!(
        component(&status, "language_model"),
        ("remote".to_owned(), "openai".to_owned())
    );
    assert_eq!(
        status.capabilities,
        ["text", "conversation_context_seed", "persona_control"]
    );
    encode_gateway_message_for_version(&GatewayMessage::Ready { status }, CLIENT_PROTOCOL_VERSION)
        .unwrap();
}

#[test]
fn unknown_profile_and_backend_values_fail_closed() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();

    for profile in ["meeting", "Online", "online ", ""] {
        let path = write_config(
            fixture.path(),
            &ONLINE_CONFIG.replacen(
                "profile = \"online\"",
                &format!("profile = \"{profile}\""),
                1,
            ),
        );
        assert!(
            GatewayConfig::validate(&path).is_err(),
            "accepted {profile:?}"
        );
    }

    for backend in ["openai", "openai_compatible", "OpenaiCompatible"] {
        let path = write_config(
            fixture.path(),
            &ONLINE_CONFIG.replacen(
                "backend = \"openai-compatible\"",
                &format!("backend = \"{backend}\""),
                1,
            ),
        );
        assert!(
            GatewayConfig::validate(&path).is_err(),
            "accepted {backend}"
        );
    }
}

#[test]
fn an_online_configuration_requires_every_named_credential_variable() {
    set_online_credential();
    let missing = "CONVERSATION_TEST_ABSENT_CREDENTIAL";
    std::env::remove_var(missing);

    for section in [
        "provider = \"openai\"",
        "provider = \"openai-streaming\"",
        "provider = \"openai-compatible-streaming\"",
    ] {
        // Replace only the credential reference that follows this provider label.
        let position = ONLINE_CONFIG.find(section).unwrap();
        let (head, tail) = ONLINE_CONFIG.split_at(position);
        let contents = format!("{head}{}", tail.replacen(ONLINE_CREDENTIAL_ENV, missing, 1));

        let fixture = tempfile::tempdir().unwrap();
        let path = write_config(fixture.path(), &contents);

        let error = GatewayConfig::validate(&path).unwrap_err().to_string();

        assert!(error.contains(missing), "for {section}: {error}");
        assert!(!error.contains(ONLINE_CREDENTIAL_VALUE));
    }
}

#[test]
fn an_online_configuration_rejects_endpoints_that_are_not_remote_https() {
    set_online_credential();
    for endpoint in [
        "http://api.example.invalid/v1",
        "https://127.0.0.1:8443/v1",
        "https://localhost/v1",
        "https://[::1]/v1",
        "https://user:password@api.example.invalid/v1",
        "https://api.example.invalid/v1?token=value",
        "https://api.example.invalid/v1#fragment",
        "ftp://api.example.invalid/v1",
        "not-a-url",
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let contents = ONLINE_CONFIG.replacen("https://api.example.invalid/v1", endpoint, 1);
        let path = write_config(fixture.path(), &contents);

        assert!(
            GatewayConfig::validate(&path).is_err(),
            "accepted language endpoint {endpoint}"
        );

        let contents = ONLINE_CONFIG.replacen(
            "endpoint = \"https://api.example.invalid/v1\"\nmodel = \"operator-supplied-tts-model\"",
            &format!("endpoint = \"{endpoint}\"\nmodel = \"operator-supplied-tts-model\""),
            1,
        );
        let path = write_config(fixture.path(), &contents);

        assert!(
            GatewayConfig::validate(&path).is_err(),
            "accepted speech endpoint {endpoint}"
        );

        let contents = ONLINE_CONFIG.replacen(
            "endpoint = \"wss://api.example.invalid/v1/realtime?intent=transcription\"\nmodel = \"operator-supplied-transcription-model\"",
            &format!(
                "endpoint = \"{endpoint}\"\nmodel = \"operator-supplied-transcription-model\""
            ),
            1,
        );
        let path = write_config(fixture.path(), &contents);

        assert!(
            GatewayConfig::validate(&path).is_err(),
            "accepted ASR endpoint {endpoint}"
        );
    }

    let fixture = tempfile::tempdir().unwrap();
    let contents = ONLINE_CONFIG.replacen(
        "endpoint = \"wss://api.example.invalid/v1/realtime?intent=transcription\"\nmodel = \"operator-supplied-transcription-model\"\n",
        "",
        1,
    );
    let path = write_config(fixture.path(), &contents);
    assert!(
        GatewayConfig::validate(&path).is_err(),
        "accepted missing ASR endpoint"
    );
}

#[test]
fn an_offline_configuration_still_rejects_remote_endpoints_and_executions() {
    let fixture = tempfile::tempdir().unwrap();
    let contents = VALID_CONFIG.replacen(
        "endpoint = \"http://127.0.0.1:11434\"",
        "endpoint = \"https://api.example.invalid/v1\"",
        1,
    );
    let path = write_config(fixture.path(), &contents);
    assert!(GatewayConfig::validate(&path).is_err());

    let contents = VALID_CONFIG.replacen("execution = \"local\"", "execution = \"remote\"", 1);
    let path = write_config(fixture.path(), &contents);
    assert!(GatewayConfig::validate(&path).is_err());
}

#[test]
fn transcription_wire_configuration_accepts_complete_wss_and_explicit_vad() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(fixture.path(), ONLINE_CONFIG);
    let validated = GatewayConfig::validate(&path);
    assert!(validated.is_ok(), "documented transcription bootstrap must be accepted without provider startup: {validated:?}");
}

#[test]
fn transcription_wire_configuration_refuses_implicit_vad_upgrade() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();
    let contents = ONLINE_CONFIG.replace("[voice.asr.server_vad]\nthreshold = 0.5\nprefix_padding_ms = 300\nsilence_duration_ms = 500\n", "");
    let path = write_config(fixture.path(), &contents);
    let error = GatewayConfig::validate(&path).unwrap_err();
    assert!(
        error.to_string().contains("explicit server VAD"),
        "missing VAD must not inherit a private default: {error}"
    );
}

#[test]
fn transcription_wire_configuration_rejects_unsupported_vad_options_and_bad_targets() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();
    for (old, new) in [
        ("threshold = 0.5", "threshold = nan"),
        ("threshold = 0.5", "threshold = -0.1"),
        ("threshold = 0.5", "threshold = 1.1"),
        ("prefix_padding_ms = 300", "prefix_padding_ms = 301"),
        ("silence_duration_ms = 500", "silence_duration_ms = 501"),
        ("threshold = 0.5", "threshold = 0.5\ncreate_response = true"),
        (
            "threshold = 0.5",
            "threshold = 0.5\ninterrupt_response = true",
        ),
        ("threshold = 0.5", "threshold = 0.5\nidle_timeout_ms = 5000"),
        (
            "operator-supplied-transcription-model",
            "gpt-realtime-whisper",
        ),
        (
            "wss://api.example.invalid/v1/realtime?intent=transcription",
            "ws://127.0.0.1:9000/realtime",
        ),
        (
            "wss://api.example.invalid/v1/realtime?intent=transcription",
            "wss://api.example.invalid/realtime#fragment",
        ),
        (
            "wss://api.example.invalid/v1/realtime?intent=transcription",
            "wss://user:password@api.example.invalid/realtime",
        ),
    ] {
        let contents = ONLINE_CONFIG.replace(old, new);
        let path = write_config(fixture.path(), &contents);
        assert!(
            GatewayConfig::validate(&path).is_err(),
            "unsupported transcription profile was admitted"
        );
    }
}

#[test]
fn online_and_offline_profiles_reject_incompatible_privacy_and_locations() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();

    // Online with local-only privacy.
    let path = write_config(
        fixture.path(),
        &ONLINE_CONFIG.replacen(
            "privacy_mode = \"cloud\"",
            "privacy_mode = \"local-only\"",
            1,
        ),
    );
    assert!(GatewayConfig::validate(&path).is_err());

    // Online with a hybrid privacy mode the runtime cannot report per component.
    let path = write_config(
        fixture.path(),
        &ONLINE_CONFIG.replacen("privacy_mode = \"cloud\"", "privacy_mode = \"hybrid\"", 1),
    );
    assert!(GatewayConfig::validate(&path).is_err());

    // Online with a locally executed language model.
    let path = write_config(
        fixture.path(),
        &ONLINE_CONFIG.replacen("execution = \"remote\"", "execution = \"local\"", 1),
    );
    assert!(GatewayConfig::validate(&path).is_err());

    // Online with remote audio; the media path stays local until it is built.
    let path = write_config(
        fixture.path(),
        &ONLINE_CONFIG.replacen(
            "execution = \"local\"\nprovider = \"local-audio\"",
            "execution = \"remote\"\nprovider = \"local-audio\"",
            1,
        ),
    );
    assert!(GatewayConfig::validate(&path).is_err());

    // Offline with a cloud privacy mode.
    let path = write_config(
        fixture.path(),
        &schema_v3_offline_config().replacen(
            "privacy_mode = \"local-only\"",
            "privacy_mode = \"cloud\"",
            1,
        ),
    );
    assert!(GatewayConfig::validate(&path).is_err());
}

#[test]
fn a_backend_must_agree_with_the_execution_it_declares() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();

    // A local backend cannot be declared remote inside an online deployment.
    let path = write_config(
        fixture.path(),
        &ONLINE_CONFIG.replacen(
            "backend = \"openai-streaming\"",
            "backend = \"whisperkit\"",
            1,
        ),
    );
    assert!(GatewayConfig::validate(&path).is_err());

    // The remote language backend cannot appear in an offline deployment.
    let path = write_config(
        fixture.path(),
        &schema_v3_offline_config().replacen(
            "backend = \"ollama-compatible\"",
            "backend = \"openai-compatible\"",
            1,
        ),
    );
    assert!(GatewayConfig::validate(&path).is_err());
}

#[test]
fn the_streaming_online_recognizer_forbids_local_model_material() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();

    for extra in [
        "model_path = \"/absolute/path/to/local-asr-model\"",
        "download = true",
        "download = false",
    ] {
        let path = write_config(
            fixture.path(),
            &ONLINE_CONFIG.replacen(
                "backend = \"openai-streaming\"",
                &format!("backend = \"openai-streaming\"\n{extra}"),
                1,
            ),
        );
        assert!(GatewayConfig::validate(&path).is_err(), "accepted {extra}");
    }
}

#[cfg(unix)]
#[test]
fn local_recognizers_still_require_a_model_path_and_disabled_download() {
    for removed in ["model_path = \"", "download = false"] {
        let fixture = GatewayFixture::voice(false);
        let contents: String = fixture
            .contents()
            .lines()
            .filter(|line| !line.starts_with(removed))
            .collect::<Vec<_>>()
            .join("\n");
        let path = write_config(fixture.directory(), &contents);

        assert!(
            GatewayConfig::validate(&path).is_err(),
            "accepted a voice ASR section without {removed}"
        );
    }
}

#[test]
fn credential_environment_names_are_bounded_and_never_carry_a_value() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();

    for name in [
        "",
        "lowercase_name",
        "0LEADING_DIGIT",
        "HAS-DASH",
        "HAS SPACE",
    ] {
        let path = write_config(
            fixture.path(),
            &ONLINE_CONFIG.replace(ONLINE_CREDENTIAL_ENV, name),
        );
        assert!(GatewayConfig::validate(&path).is_err(), "accepted {name:?}");
    }

    let oversized = "X".repeat(129);
    let path = write_config(
        fixture.path(),
        &ONLINE_CONFIG.replace(ONLINE_CREDENTIAL_ENV, &oversized),
    );
    assert!(GatewayConfig::validate(&path).is_err());
}

#[test]
fn credential_values_never_reach_diagnostics_while_the_name_may() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();

    // A successful load: the value is nowhere in the status the runtime reports.
    let path = write_config(fixture.path(), ONLINE_CONFIG);
    let status = GatewayConfig::validate(&path).unwrap();
    let rendered = format!("{status:?}");
    assert!(!rendered.contains(ONLINE_CREDENTIAL_VALUE));
    assert!(!rendered.contains(ONLINE_CREDENTIAL_ENV));

    // Every failing shape: the value is nowhere in the operator diagnostic.
    for contents in [
        ONLINE_CONFIG.replacen("https://api.example.invalid/v1", "http://127.0.0.1:1/v1", 1),
        ONLINE_CONFIG.replacen(
            "privacy_mode = \"cloud\"",
            "privacy_mode = \"local-only\"",
            1,
        ),
        ONLINE_CONFIG.replacen("schema_version = 3", "schema_version = 2", 1),
        ONLINE_CONFIG.replacen("execution = \"remote\"", "execution = \"local\"", 1),
    ] {
        let path = write_config(fixture.path(), &contents);
        let error = GatewayConfig::validate(&path).unwrap_err().to_string();
        assert!(
            !error.contains(ONLINE_CREDENTIAL_VALUE),
            "leaked in {error}"
        );
    }
}

#[test]
fn schema_three_keys_are_refused_by_older_schema_versions() {
    set_online_credential();
    std::env::set_var(RECORDING_KEY_ENV, ONLINE_CREDENTIAL_VALUE);
    let base = schema_v2_config(EXTERNAL_HOST, "language-host");
    let fixture = tempfile::tempdir().unwrap();

    for addition in [
        format!("credential_env = \"{ONLINE_CREDENTIAL_ENV}\""),
        "profile = \"online\"".to_owned(),
    ] {
        let contents = base.replacen(
            "provider = \"local-language\"",
            &format!("provider = \"local-language\"\n{addition}"),
            1,
        );
        let path = write_config(fixture.path(), &contents);
        assert!(
            GatewayConfig::validate(&path).is_err(),
            "accepted {addition}"
        );
    }

    let contents = format!(
        "{base}\n[recording]\ndirectory = \"/absolute/private/path/recordings\"\nkey_env = \"{RECORDING_KEY_ENV}\"\n"
    );
    let path = write_config(fixture.path(), &contents);
    assert!(GatewayConfig::validate(&path).is_err());
}

#[test]
fn the_recording_section_requires_an_absolute_directory_and_a_present_key() {
    std::env::set_var(RECORDING_KEY_ENV, ONLINE_CREDENTIAL_VALUE);
    let fixture = tempfile::tempdir().unwrap();
    let base = schema_v3_offline_config();

    let accepted = format!(
        "{base}\n[recording]\ndirectory = \"/absolute/private/path/recordings\"\nkey_env = \"{RECORDING_KEY_ENV}\"\n"
    );
    let path = write_config(fixture.path(), &accepted);
    assert!(GatewayConfig::validate(&path).is_ok());

    // The loader hands the sink the directory and the variable name, never a key.
    let recording_directory = tempfile::tempdir().unwrap();
    let loadable = format!(
        "{base}\n[recording]\ndirectory = \"{}\"\nkey_env = \"{RECORDING_KEY_ENV}\"\n",
        recording_directory.path().display()
    );
    let path = write_config(fixture.path(), &loadable);
    let adapters = GatewayConfig::load(&path).unwrap();
    let settings = adapters
        .recording
        .as_ref()
        .expect("recording is configured");
    assert_eq!(settings.directory(), recording_directory.path());
    assert_eq!(settings.key_env(), RECORDING_KEY_ENV);
    assert!(!format!("{settings:?}").contains(ONLINE_CREDENTIAL_VALUE));

    // The default configuration has no recording section and records nothing.
    let path = write_config(fixture.path(), &base);
    assert!(GatewayConfig::load(&path).unwrap().recording.is_none());

    for (directory, key_env) in [
        ("relative/recordings", RECORDING_KEY_ENV),
        ("/absolute/../escaping/recordings", RECORDING_KEY_ENV),
        ("", RECORDING_KEY_ENV),
        (
            "/absolute/private/path/recordings",
            "CONVERSATION_TEST_ABSENT_RECORDING_KEY",
        ),
        ("/absolute/private/path/recordings", "lowercase"),
    ] {
        let contents =
            format!("{base}\n[recording]\ndirectory = \"{directory}\"\nkey_env = \"{key_env}\"\n");
        let path = write_config(fixture.path(), &contents);
        assert!(
            GatewayConfig::validate(&path).is_err(),
            "accepted {directory} / {key_env}"
        );
    }
}

#[test]
fn the_recording_section_takes_bounded_safety_limits_with_conservative_defaults() {
    use conversation_runtime::{RecordingLimits, SilenceAutoStop};

    std::env::set_var(RECORDING_KEY_ENV, ONLINE_CREDENTIAL_VALUE);
    let fixture = tempfile::tempdir().unwrap();
    let recording_directory = tempfile::tempdir().unwrap();
    let base = schema_v3_offline_config();
    let section = |extra: &str| {
        format!(
            "{base}\n[recording]\ndirectory = \"{}\"\nkey_env = \"{RECORDING_KEY_ENV}\"\n{extra}",
            recording_directory.path().display()
        )
    };
    let limits = |extra: &str| {
        let path = write_config(fixture.path(), &section(extra));
        *GatewayConfig::load(&path)
            .unwrap()
            .recording
            .expect("recording is configured")
            .limits()
    };
    const MIB: u64 = 1024 * 1024;

    // A schema 3 file written before the limits existed loads unchanged, under the defaults.
    assert_eq!(limits(""), RecordingLimits::default());
    assert_eq!(limits("").silence_auto_stop(), None);

    assert_eq!(
        limits(
            "min_free_disk_mb = 1024\nmax_duration_minutes = 60\nmax_size_mb = 2048\n\
             silence_stop_minutes = 30\nsilence_stop_grace_seconds = 120\n"
        ),
        RecordingLimits::new(
            1024 * MIB,
            60 * 60 * 1_000,
            2048 * MIB,
            Some(SilenceAutoStop::new(30 * 60 * 1_000, 120_000).unwrap()),
        )
        .unwrap()
    );
    assert_eq!(
        limits("silence_stop_minutes = 10\n").silence_auto_stop(),
        Some(SilenceAutoStop::new(10 * 60 * 1_000, 60_000).unwrap())
    );

    for (extra, reason) in [
        ("min_free_disk_mb = 63\n", "below the floor bound"),
        ("min_free_disk_mb = 1048577\n", "above the floor bound"),
        ("max_duration_minutes = 0\n", "zero duration"),
        ("max_duration_minutes = 1441\n", "over a day"),
        ("max_size_mb = 15\n", "below the size bound"),
        ("max_size_mb = 8192\n", "beyond finalized recovery"),
        ("silence_stop_minutes = 0\n", "zero silence"),
        ("silence_stop_minutes = 1441\n", "silence over a day"),
        (
            "silence_stop_minutes = 5\nsilence_stop_grace_seconds = 9\n",
            "short grace",
        ),
        (
            "silence_stop_minutes = 5\nsilence_stop_grace_seconds = 3601\n",
            "long grace",
        ),
        (
            "silence_stop_grace_seconds = 60\n",
            "grace without silence stop",
        ),
        ("max_duration_minutes = -1\n", "negative"),
        ("silence_auto_stop = true\n", "unknown key"),
    ] {
        let path = write_config(fixture.path(), &section(extra));
        assert!(GatewayConfig::validate(&path).is_err(), "accepted {reason}");
    }
}

#[test]
fn model_and_voice_identifiers_are_bounded_in_both_profiles() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();
    let oversized = "x".repeat(257);
    let oversized_voice = "v".repeat(129);

    for (needle, replacement) in [
        ("operator-supplied-text-model", oversized.as_str()),
        ("operator-supplied-transcription-model", oversized.as_str()),
        ("operator-supplied-tts-model", oversized.as_str()),
        ("operator-supplied-voice", oversized_voice.as_str()),
        ("operator-supplied-voice", ""),
        ("operator-supplied-tts-model", ""),
    ] {
        let path = write_config(
            fixture.path(),
            &ONLINE_CONFIG.replacen(needle, replacement, 1),
        );
        assert!(
            GatewayConfig::validate(&path).is_err(),
            "accepted {needle} = {replacement:?}"
        );
    }
}

#[test]
fn the_voice_response_mode_defaults_to_automatic_and_accepts_the_external_gate() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();

    let path = write_config(
        fixture.path(),
        &ONLINE_CONFIG.replacen("response_mode = \"external_gate\"\n", "", 1),
    );
    assert!(GatewayConfig::validate(&path).is_ok());

    let path = write_config(
        fixture.path(),
        &ONLINE_CONFIG.replacen(
            "response_mode = \"external_gate\"",
            "response_mode = \"automatic\"",
            1,
        ),
    );
    assert!(GatewayConfig::validate(&path).is_ok());

    for invalid in ["external-gate", "gated", ""] {
        let path = write_config(
            fixture.path(),
            &ONLINE_CONFIG.replacen("\"external_gate\"", &format!("\"{invalid}\""), 1),
        );
        assert!(
            GatewayConfig::validate(&path).is_err(),
            "accepted {invalid}"
        );
    }
}

#[test]
fn the_published_meeting_online_example_configuration_stays_valid() {
    std::env::set_var("OPENAI_API_KEY", ONLINE_CREDENTIAL_VALUE);
    std::env::set_var("MEETING_RECORDING_KEY", ONLINE_CREDENTIAL_VALUE);
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../configs/gateway.meeting-online.example.toml");

    let status = GatewayConfig::validate(&path).unwrap();

    assert_eq!(status.profile, "online");
    assert_eq!(status.privacy_mode, "cloud");
    assert_eq!(status.language_location, "remote");
    assert!(status
        .components
        .iter()
        .any(|component| component.execution_location == "remote"));
    encode_gateway_message_for_version(&GatewayMessage::Ready { status }, CLIENT_PROTOCOL_VERSION)
        .unwrap();
}

#[test]
fn the_published_offline_example_configuration_stays_offline() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/gateway.example.toml");

    let status = GatewayConfig::validate(&path).unwrap();

    assert_eq!(status.profile, "offline");
    assert_eq!(status.privacy_mode, "local_only");
    assert_eq!(status.language_location, "local");
}

#[test]
fn the_online_profile_constructs_remote_adapters_without_a_local_fallback() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();
    let path = write_config(fixture.path(), ONLINE_CONFIG);

    let adapters = GatewayConfig::load(&path).unwrap();

    assert_eq!(adapters.status.profile, "online");
    assert!(adapters.voice.is_some());
    assert!(adapters
        .status
        .components
        .iter()
        .any(|component| component.kind == "language_model"
            && component.execution_location == "remote"));
}

// ---------------------------------------------------------------------------
// [speaker_identity]: validated completely, then the named voice embedding
// model is read, checked against its digest, loaded and run once.
// ---------------------------------------------------------------------------

/// Deliberately fake signature keys: 64 hexadecimal characters, nothing more.
const SPEAKER_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_SPEAKER_KEY: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
const TOY_MODEL_KIND: &str = "wespeaker-fbank-v1";

/// One of the engine's toy model files, made for the tests: a real model's shape, no weights.
fn toy_model(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/speaker-embedding/tests/fixtures/speaker-embedding")
        .join(name)
        .canonicalize()
        .unwrap()
}

fn file_digest(path: &Path) -> String {
    speaker_model_digest(&std::fs::read(path).unwrap())
}

/// The three model lines naming `path` with `sha256`.
fn model_lines(path: &Path, sha256: &str) -> String {
    format!(
        "model = \"{TOY_MODEL_KIND}\"\nmodel_path = \"{}\"\nmodel_sha256 = \"{sha256}\"\n",
        toml_path(path)
    )
}

/// A complete section naming `key_env` and the toy model. The values follow the runtime's own
/// test policy.
fn speaker_identity_section(key_env: &str) -> String {
    let model = toy_model("toy-speaker.onnx");
    format!(
        "\n[speaker_identity]\nkey_env = \"{key_env}\"\nwait_ms = 1000\nconfident_score = 0.80\npossible_score = 0.60\nmargin = 0.10\nanchor_score = 0.85\nmin_sample_ms = 1500\nmaturity_speech_ms = 5000\nrefinement_cap = 3\n{}",
        model_lines(&model, &file_digest(&model))
    )
}

/// A fresh, initialized memory database inside `directory`.
fn initialized_database(directory: &Path) -> PathBuf {
    let database = directory.join("runtime.sqlite3");
    SqliteMemoryStore::initialize(&database).unwrap();
    database
}

fn ecapa() -> SignatureModel {
    SignatureModel::new("ecapa", "1").unwrap()
}

/// Stores one voice signature for the owner under `key_hex`, which binds the store to it.
fn store_a_signature(database: &Path, key_hex: &str) {
    let draft = VoiceSignatureDraft::new(
        ecapa(),
        SignatureRole::Enrolment,
        vec![1.0, 0.5],
        1_800,
        UnixTimestampMillis::new(1_000).unwrap(),
        SignatureSource::Conversation(SessionId::new(7)),
    )
    .unwrap();
    SqliteMemoryStore::open(database)
        .unwrap()
        .add_signature(
            &SignatureKey::from_hex(key_hex).unwrap(),
            PersonId::OWNER,
            draft,
        )
        .unwrap();
}

/// Schema 3, offline, with `[memory]` on `database` and a complete `[speaker_identity]`.
fn speaker_identity_config(database: &Path, key_env: &str) -> String {
    format!(
        "{}\n[memory]\ndatabase = \"{}\"\nmaximum_items = 4\nmaximum_bytes = 4096\n{}",
        schema_v3_offline_config(),
        toml_path(database),
        speaker_identity_section(key_env)
    )
}

/// The same configuration with the model lines naming `path` and `sha256` instead.
fn speaker_identity_config_with_model(
    database: &Path,
    key_env: &str,
    path: &Path,
    sha256: &str,
) -> String {
    let toy = toy_model("toy-speaker.onnx");
    speaker_identity_config(database, key_env).replacen(
        &model_lines(&toy, &file_digest(&toy)),
        &model_lines(path, sha256),
        1,
    )
}

fn validate_error(path: &Path) -> String {
    GatewayConfig::validate(path).unwrap_err().to_string()
}

fn load_error(path: &Path) -> String {
    GatewayConfig::load(path).unwrap_err().to_string()
}

/// `validate` and `load` both stop with `expected`, which names no path, digest or key.
fn assert_startup_stops(path: &Path, expected: &str, model: &Path, sha256: &str) {
    for error in [validate_error(path), load_error(path)] {
        assert_eq!(error, expected);
        assert!(!error.contains(&model.display().to_string()), "{error}");
        assert!(!error.contains(sha256), "{error}");
        assert!(!error.contains(SPEAKER_KEY), "{error}");
    }
}

#[test]
fn a_configuration_naming_a_model_file_starts() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_COMPLETE";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let path = write_config(fixture.path(), &speaker_identity_config(&database, key_env));

    GatewayConfig::validate(&path).unwrap();
    let adapters = GatewayConfig::load(&path).unwrap();
    let identity = adapters.speaker_identity.expect("speaker identity");
    let model = identity.embedder.model();
    assert_eq!(model.id(), TOY_MODEL_KIND);
    assert_eq!(model.version(), file_digest(&toy_model("toy-speaker.onnx")));

    // The same file without the section is an ordinary, loadable deployment.
    let without = write_config(
        fixture.path(),
        speaker_identity_config(&database, key_env)
            .split("\n[speaker_identity]")
            .next()
            .unwrap(),
    );
    GatewayConfig::validate(&without).unwrap();
    let adapters = GatewayConfig::load(&without).unwrap();
    assert!(adapters.memory_store.is_some());
    assert!(adapters.speaker_identity.is_none());
}

#[test]
fn a_missing_model_file_stops_startup() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_MISSING_MODEL";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let sha256 = file_digest(&toy_model("toy-speaker.onnx"));
    let expected = "speaker identity model file could not be read";

    let missing = fixture.path().join("absent.onnx");
    let path = write_config(
        fixture.path(),
        &speaker_identity_config_with_model(&database, key_env, &missing, &sha256),
    );
    assert_startup_stops(&path, expected, &missing, &sha256);

    let directory = fixture.path().join("a-directory.onnx");
    std::fs::create_dir(&directory).unwrap();
    let path = write_config(
        fixture.path(),
        &speaker_identity_config_with_model(&database, key_env, &directory, &sha256),
    );
    assert_startup_stops(&path, expected, &directory, &sha256);
}

#[test]
fn a_model_file_with_another_digest_stops_startup() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_OTHER_DIGEST";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let model = toy_model("toy-speaker.onnx");
    let zeros = "0".repeat(64);
    let path = write_config(
        fixture.path(),
        &speaker_identity_config_with_model(&database, key_env, &model, &zeros),
    );

    assert_startup_stops(
        &path,
        "speaker identity model file does not match model_sha256",
        &model,
        &zeros,
    );
    // Nor does the file's own digest reach the message.
    assert!(!validate_error(&path).contains(&file_digest(&model)));
}

#[test]
fn a_file_that_is_not_a_model_stops_startup() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_NOT_A_MODEL";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let not_a_model = fixture.path().join("not-a-model.onnx");
    std::fs::write(&not_a_model, vec![0x5A_u8; 1_024]).unwrap();
    let sha256 = file_digest(&not_a_model);
    let path = write_config(
        fixture.path(),
        &speaker_identity_config_with_model(&database, key_env, &not_a_model, &sha256),
    );

    assert_startup_stops(
        &path,
        "speaker identity model could not be loaded",
        &not_a_model,
        &sha256,
    );
}

#[test]
fn a_model_that_gives_no_vector_stops_startup() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_NO_VECTOR";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let model = toy_model("toy-no-vector.onnx");
    let sha256 = file_digest(&model);
    let path = write_config(
        fixture.path(),
        &speaker_identity_config_with_model(&database, key_env, &model, &sha256),
    );

    assert_startup_stops(
        &path,
        "speaker identity model did not give a voice signature for the test input",
        &model,
        &sha256,
    );
}

#[test]
fn the_model_keys_are_checked_for_form_before_any_file_is_opened() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_MODEL_FORM";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let model = toy_model("toy-speaker.onnx");
    let sha256 = file_digest(&model);
    let complete = speaker_identity_config(&database, key_env);

    let kind = write_config(
        fixture.path(),
        &complete.replacen(
            &format!("model = \"{TOY_MODEL_KIND}\""),
            "model = \"ecapa\"",
            1,
        ),
    );
    let expected = "speaker identity model must be a supported kind";
    assert_eq!(validate_error(&kind), expected);
    assert_eq!(load_error(&kind), expected);

    // A relative path is refused for its form, though no file by that name exists.
    let relative = Path::new("models/voice.onnx");
    let path = write_config(
        fixture.path(),
        &speaker_identity_config_with_model(&database, key_env, relative, &sha256),
    );
    let expected = "speaker identity model_path must be an absolute path";
    assert_eq!(validate_error(&path), expected);
    assert_eq!(load_error(&path), expected);

    let expected = "speaker identity model_sha256 must be 64 hexadecimal characters";
    for malformed in [sha256[..63].to_owned(), format!("{}g", &sha256[..63])] {
        // Against a path that does not exist, so the form is all that is checked.
        let path = write_config(
            fixture.path(),
            &speaker_identity_config_with_model(
                &database,
                key_env,
                &fixture.path().join("absent.onnx"),
                &malformed,
            ),
        );
        assert_eq!(validate_error(&path), expected, "{malformed}");
        assert_eq!(load_error(&path), expected, "{malformed}");
        assert!(!validate_error(&path).contains(&malformed));
    }

    // The values are checked before the model keys.
    let path = write_config(
        fixture.path(),
        &complete
            .replacen("wait_ms = 1000", "wait_ms = 99", 1)
            .replacen(
                &format!("model = \"{TOY_MODEL_KIND}\""),
                "model = \"ecapa\"",
                1,
            ),
    );
    assert_eq!(
        validate_error(&path),
        "speaker identity wait_ms must be within 100..=5000"
    );

    // An upper-case digest names the same file.
    let path = write_config(
        fixture.path(),
        &speaker_identity_config_with_model(
            &database,
            key_env,
            &model,
            &sha256.to_ascii_uppercase(),
        ),
    );
    GatewayConfig::validate(&path).unwrap();
    GatewayConfig::load(&path).unwrap();
}

#[test]
fn the_turn_audio_record_path_is_optional_absolute_and_in_an_existing_directory() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_TURN_AUDIO_RECORD";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let complete = speaker_identity_config(&database, key_env);
    let with_record =
        |record: &Path| format!("{complete}turn_audio_record = \"{}\"\n", toml_path(record));

    // Optional: the complete section has no record and starts.
    GatewayConfig::validate(&write_config(fixture.path(), &complete)).unwrap();

    // An absolute path in an existing directory starts, and nothing is created until a
    // session begins.
    let record = fixture.path().join("turn-audio.tsv");
    let path = write_config(fixture.path(), &with_record(&record));
    GatewayConfig::validate(&path).unwrap();
    GatewayConfig::load(&path).unwrap();
    assert!(!record.exists());

    let expected =
        "speaker identity turn_audio_record must be an absolute path in an existing directory";
    let a_file = fixture.path().join("a-file");
    std::fs::write(&a_file, b"").unwrap();
    for refused in [
        PathBuf::from("records/turn-audio.tsv"),
        PathBuf::from("turn-audio.tsv"),
        fixture.path().join("absent").join("turn-audio.tsv"),
        a_file.join("turn-audio.tsv"),
        PathBuf::from("/"),
    ] {
        let path = write_config(fixture.path(), &with_record(&refused));
        for error in [validate_error(&path), load_error(&path)] {
            assert_eq!(error, expected, "{}", refused.display());
            assert!(!error.contains("turn-audio.tsv"), "{error}");
            assert!(
                !error.contains(&fixture.path().display().to_string()),
                "{error}"
            );
        }
    }

    // Checked after the model keys.
    let path = write_config(
        fixture.path(),
        &with_record(Path::new("turn-audio.tsv")).replacen(
            &format!("model = \"{TOY_MODEL_KIND}\""),
            "model = \"ecapa\"",
            1,
        ),
    );
    assert_eq!(
        validate_error(&path),
        "speaker identity model must be a supported kind"
    );
}

#[test]
fn speaker_identity_requires_schema_three_and_a_memory_section() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_SCHEMA";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let memory = format!(
        "\n[memory]\ndatabase = \"{}\"\nmaximum_items = 4\nmaximum_bytes = 4096\n",
        toml_path(&database)
    );
    let section = speaker_identity_section(key_env);

    for legacy in [
        VALID_CONFIG.to_owned(),
        schema_v2_config(EXTERNAL_HOST, "language-host"),
    ] {
        // With and without [memory]: the schema is checked first.
        for contents in [
            format!("{legacy}{memory}{section}"),
            format!("{legacy}{section}"),
        ] {
            let path = write_config(fixture.path(), &contents);
            assert_eq!(
                validate_error(&path),
                "speaker_identity requires schema_version 3"
            );
            assert_eq!(
                load_error(&path),
                "speaker_identity requires schema_version 3"
            );
        }
    }

    // Schema 3 without [memory], even with the key unset: memory is checked before the key.
    std::env::remove_var("CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_SCHEMA_UNSET");
    for key in [
        key_env,
        "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_SCHEMA_UNSET",
    ] {
        let path = write_config(
            fixture.path(),
            &format!(
                "{}{}",
                schema_v3_offline_config(),
                speaker_identity_section(key)
            ),
        );
        assert_eq!(
            validate_error(&path),
            "speaker identity requires a memory section"
        );
        assert_eq!(
            load_error(&path),
            "speaker identity requires a memory section"
        );
    }
}

#[test]
fn the_speaker_identity_key_must_be_present_and_well_formed() {
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());

    // Check 3: the environment reference itself.
    let unset = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_UNSET";
    std::env::remove_var(unset);
    let empty = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_EMPTY";
    std::env::set_var(empty, "  ");
    for (key_env, expected) in [
        (
            unset.to_owned(),
            format!("speaker identity key environment variable {unset} is not set"),
        ),
        (
            empty.to_owned(),
            format!("speaker identity key environment variable {empty} is not set"),
        ),
        (
            String::new(),
            "speaker identity key environment variable name must be within 1..=128 bytes"
                .to_owned(),
        ),
        (
            "lowercase_key".to_owned(),
            "speaker identity key environment variable name must be uppercase ASCII letters, digits, and underscores".to_owned(),
        ),
    ] {
        let path = write_config(fixture.path(), &speaker_identity_config(&database, &key_env));
        assert_eq!(validate_error(&path), expected, "key_env {key_env:?}");
        assert_eq!(load_error(&path), expected, "key_env {key_env:?}");
    }

    // Check 4: the value is set but is not a 256-bit key as 64 hexadecimal characters.
    let malformed_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_MALFORMED";
    for malformed in [
        "fake-not-a-real-key",
        &SPEAKER_KEY[..63],
        &format!("{SPEAKER_KEY}0"),
    ] {
        std::env::set_var(malformed_env, malformed);
        let path = write_config(
            fixture.path(),
            &speaker_identity_config(&database, malformed_env),
        );
        let expected = "speaker identity key must hold a 256-bit key as 64 hexadecimal characters";
        assert_eq!(validate_error(&path), expected);
        assert_eq!(load_error(&path), expected);
        assert!(!validate_error(&path).contains(malformed));

        // The key is checked before the values.
        let path = write_config(
            fixture.path(),
            &speaker_identity_config(&database, malformed_env).replacen(
                "wait_ms = 1000",
                "wait_ms = 99",
                1,
            ),
        );
        assert_eq!(validate_error(&path), expected);
    }
}

#[test]
fn a_different_speaker_identity_key_is_refused_for_a_store_already_bound() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_BOUND";
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let path = write_config(fixture.path(), &speaker_identity_config(&database, key_env));

    // A signature stored under this key binds the store to it for good.
    std::env::set_var(key_env, SPEAKER_KEY);
    GatewayConfig::validate(&path).unwrap();
    store_a_signature(&database, SPEAKER_KEY);

    let mismatch =
        "speaker identity key does not match the key this memory store's voice signatures were stored with";
    std::env::set_var(key_env, OTHER_SPEAKER_KEY);
    assert_eq!(validate_error(&path), mismatch);
    assert_eq!(load_error(&path), mismatch);
    // The refused key did not replace the bound one, and the mismatch outranks the values.
    let invalid_wait = write_config(
        fixture.path(),
        &speaker_identity_config(&database, key_env).replacen("wait_ms = 1000", "wait_ms = 99", 1),
    );
    assert_eq!(validate_error(&invalid_wait), mismatch);

    std::env::set_var(key_env, SPEAKER_KEY);
    let path = write_config(fixture.path(), &speaker_identity_config(&database, key_env));
    GatewayConfig::validate(&path).unwrap();
    assert!(GatewayConfig::load(&path)
        .unwrap()
        .speaker_identity
        .is_some());
}

#[test]
fn a_mistyped_key_on_a_new_store_is_corrected_by_supplying_the_right_key() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_CORRECTED";
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let path = write_config(fixture.path(), &speaker_identity_config(&database, key_env));

    // Both keys pass the key check, and the configuration starts with each.
    std::env::set_var(key_env, OTHER_SPEAKER_KEY);
    GatewayConfig::validate(&path).unwrap();
    std::env::set_var(key_env, SPEAKER_KEY);
    GatewayConfig::validate(&path).unwrap();
    assert!(GatewayConfig::load(&path)
        .unwrap()
        .speaker_identity
        .is_some());

    store_a_signature(&database, SPEAKER_KEY);
    let store = SqliteMemoryStore::open(&database).unwrap();
    let signatures = store
        .signatures(&SignatureKey::from_hex(SPEAKER_KEY).unwrap(), &ecapa())
        .unwrap();
    assert_eq!(signatures.len(), 1);
    assert_eq!(signatures[0].person(), PersonId::OWNER);
    assert_eq!(signatures[0].embedding(), &[1.0, 0.5]);
}

#[test]
fn speaker_identity_values_are_required_and_bounded() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_VALUES";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let complete = speaker_identity_config(&database, key_env);

    for line in [
        format!("key_env = \"{key_env}\""),
        "wait_ms = 1000".to_owned(),
        "confident_score = 0.80".to_owned(),
        "possible_score = 0.60".to_owned(),
        "margin = 0.10".to_owned(),
        "anchor_score = 0.85".to_owned(),
        "min_sample_ms = 1500".to_owned(),
        "maturity_speech_ms = 5000".to_owned(),
        "refinement_cap = 3".to_owned(),
        format!("model = \"{TOY_MODEL_KIND}\""),
        format!(
            "model_path = \"{}\"",
            toml_path(&toy_model("toy-speaker.onnx"))
        ),
        format!(
            "model_sha256 = \"{}\"",
            file_digest(&toy_model("toy-speaker.onnx"))
        ),
    ] {
        assert!(complete.contains(&format!("\n{line}\n")), "{line}");
        let path = write_config(
            fixture.path(),
            &complete.replacen(&format!("\n{line}\n"), "\n", 1),
        );
        let expected = "gateway configuration file was not valid TOML";
        assert_eq!(validate_error(&path), expected, "without {line}");
        assert_eq!(load_error(&path), expected, "without {line}");
    }

    let wait_error = "speaker identity wait_ms must be within 100..=5000";
    for wait in ["wait_ms = 99", "wait_ms = 5001", "wait_ms = 0"] {
        let path = write_config(
            fixture.path(),
            &complete.replacen("wait_ms = 1000", wait, 1),
        );
        assert_eq!(validate_error(&path), wait_error, "{wait}");
        assert_eq!(load_error(&path), wait_error, "{wait}");
    }
    for wait in ["wait_ms = 100", "wait_ms = 5000"] {
        let path = write_config(
            fixture.path(),
            &complete.replacen("wait_ms = 1000", wait, 1),
        );
        GatewayConfig::validate(&path).unwrap_or_else(|error| panic!("{wait}: {error}"));
    }

    let thresholds_error = "speaker identity thresholds are not valid";
    for (from, to) in [
        ("possible_score = 0.60", "possible_score = 0.90"),
        ("anchor_score = 0.85", "anchor_score = 1.5"),
        ("margin = 0.10", "margin = -0.10"),
        ("possible_score = 0.60", "possible_score = nan"),
        ("min_sample_ms = 1500", "min_sample_ms = 1499"),
        ("maturity_speech_ms = 5000", "maturity_speech_ms = 1000"),
        ("refinement_cap = 3", "refinement_cap = 1000"),
    ] {
        let path = write_config(fixture.path(), &complete.replacen(from, to, 1));
        assert_eq!(validate_error(&path), thresholds_error, "{to}");
        assert_eq!(load_error(&path), thresholds_error, "{to}");
    }

    // wait_ms is checked before the thresholds.
    let path = write_config(
        fixture.path(),
        &complete
            .replacen("wait_ms = 1000", "wait_ms = 99", 1)
            .replacen("possible_score = 0.60", "possible_score = 0.90", 1),
    );
    assert_eq!(validate_error(&path), wait_error);
}

#[test]
fn rejects_unknown_speaker_identity_fields() {
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_UNKNOWN";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let path = write_config(
        fixture.path(),
        &format!(
            "{}enrolment_score = 0.9\n",
            speaker_identity_config(&database, key_env)
        ),
    );

    let expected = "gateway configuration file was not valid TOML";
    assert_eq!(validate_error(&path), expected);
    assert_eq!(load_error(&path), expected);
}

#[test]
fn configurations_without_the_section_are_unchanged() {
    std::env::set_var("OPENAI_API_KEY", ONLINE_CREDENTIAL_VALUE);
    std::env::set_var("MEETING_RECORDING_KEY", ONLINE_CREDENTIAL_VALUE);
    let configs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs");

    for (name, profile) in [
        ("gateway.example.toml", "offline"),
        ("gateway.meeting-online.example.toml", "online"),
        ("gateway.toggle.example.toml", "online"),
    ] {
        let path = configs.join(name).canonicalize().unwrap();
        let contents = std::fs::read_to_string(&path).unwrap();
        assert!(
            !contents
                .lines()
                .any(|line| line.trim_start().starts_with("[speaker_identity]")),
            "{name} enables speaker identity"
        );
        let status =
            GatewayConfig::validate(&path).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(status.profile, profile, "{name}");
    }

    let offline = configs.join("gateway.example.toml").canonicalize().unwrap();
    let adapters = GatewayConfig::load(&offline).unwrap();
    assert_eq!(adapters.status.profile, "offline");
    assert!(adapters.memory_store.is_none());
}

/// `[memory]` on `database`, for appending to a configuration.
fn memory_section(database: &Path) -> String {
    format!(
        "\n[memory]\ndatabase = \"{}\"\nmaximum_items = 4\nmaximum_bytes = 4096\n",
        toml_path(database)
    )
}

#[test]
fn an_online_language_model_refuses_memory_without_speaker_identity() {
    set_online_credential();
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let path = write_config(
        fixture.path(),
        &(ONLINE_CONFIG.to_owned() + &memory_section(&database)),
    );

    let expected = "memory requires a local language model: stored memories never leave this machine, so with a remote one [memory] may only hold people and voices for [speaker_identity]";
    assert_eq!(validate_error(&path), expected);
    assert_eq!(load_error(&path), expected);
    // The people command sends nothing to a model, and deleting people without the section is
    // how a store bound to a mistyped key is recovered.
    assert!(GatewayConfig::people_access(&path).is_ok());
}

/// The store then holds people and voices only. The wire ties `memory_enabled` to the memory
/// capabilities, so a status that says memory is off advertises neither.
#[test]
fn an_online_deployment_with_speaker_identity_keeps_the_store_and_reports_memory_off() {
    set_online_credential();
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_ONLINE_MEMORY";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let path = write_config(
        fixture.path(),
        &(ONLINE_CONFIG.to_owned()
            + &memory_section(&database)
            + &speaker_identity_section(key_env)),
    );

    let adapters = GatewayConfig::load(&path).unwrap();

    assert!(adapters.memory_store.is_some());
    assert!(adapters.speaker_identity.is_some());
    let status = adapters.status;
    assert!(!status.memory_enabled);
    assert_eq!(status.memory_location, None);
    assert!(!status
        .components
        .iter()
        .any(|component| component.kind == "memory"));
    assert!(!status
        .capabilities
        .iter()
        .any(|capability| capability.starts_with("memory_")));
    assert_eq!(GatewayConfig::validate(&path).unwrap(), status);
    encode_gateway_message_for_version(
        &GatewayMessage::Ready {
            status: status.clone(),
        },
        3,
    )
    .unwrap();
}

#[test]
fn memory_extraction_refuses_a_remote_language_model() {
    set_online_credential();
    let key_env = "CONVERSATION_TEST_SPEAKER_IDENTITY_KEY_ONLINE_EXTRACTION";
    std::env::set_var(key_env, SPEAKER_KEY);
    let fixture = tempfile::tempdir().unwrap();
    let database = initialized_database(fixture.path());
    let path = write_config(
        fixture.path(),
        &(ONLINE_CONFIG.to_owned()
            + &memory_section(&database)
            + "\n[memory.extraction]\n"
            + &speaker_identity_section(key_env)),
    );

    let expected = "memory extraction requires a local language model";
    assert_eq!(validate_error(&path), expected);
    assert_eq!(load_error(&path), expected);
}
