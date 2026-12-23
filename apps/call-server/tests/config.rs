use conversation_call_server::CallServerConfig;

const EXAMPLE: &str = include_str!("../../../configs/call-server.example.toml");

fn set_keys() {
    for name in [
        "CALL_SERVER_SERVICE_KEY",
        "CALL_SERVER_RECOGNITION_KEY",
        "CALL_SERVER_SPEECH_KEY",
    ] {
        std::env::set_var(name, "0123456789abcdef0123456789abcdef");
    }
    std::env::set_var("CALL_SERVER_SHORT_KEY", "short-secret");
}

fn refusal(from: &str, to: &str) -> String {
    set_keys();
    let text = EXAMPLE.replacen(from, to, 1);
    assert_ne!(text, EXAMPLE, "{from} is not in the example");
    match CallServerConfig::parse(&text) {
        Ok(_) => panic!("accepted {to}"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn the_published_example_loads() {
    set_keys();
    assert!(CallServerConfig::parse(EXAMPLE).is_ok());
}

#[test]
fn unsafe_or_wrong_values_stop_startup_and_say_which() {
    for (from, to, says) in [
        ("schema_version = 1", "schema_version = 2", "schema_version"),
        ("max_calls = 4", "max_cals = 4", "max_cals"),
        ("max_calls = 4", "max_calls = 0", "limits.max_calls"),
        (
            "max_calls_per_subject = 1",
            "max_calls_per_subject = 5",
            "limits.max_calls_per_subject",
        ),
        ("127.0.0.1:8790", "0.0.0.0:8790", "behind_tls_proxy"),
        (
            "\"CALL_SERVER_SERVICE_KEY\"",
            "\"CALL_SERVER_SHORT_KEY\"",
            "32 characters",
        ),
        (
            "\"CALL_SERVER_SPEECH_KEY\"",
            "\"CALL_SERVER_MISSING_KEY\"",
            "speech.credential_env",
        ),
        (
            "[\"https://product.example\"]",
            "[\"https://product.example/\"]",
            "allowed_origins",
        ),
        (
            "[\"https://product.example\"]",
            "[\"*\"]",
            "allowed_origins",
        ),
        ("[\"https://product.example\"]", "[]", "allowed_origins"),
        (
            "endpoint = \"https://speech",
            "endpoint = \"http://speech",
            "allow_plain_http",
        ),
        (
            "url = \"https://product",
            "url = \"https://user:secret@product",
            "must not carry credentials",
        ),
        ("/{conversation_id}/abort", "/abort", "{conversation_id}"),
        (
            "abort_url = \"https://product.example",
            "abort_url = \"https://other.example",
            "same server",
        ),
        ("[\"Language\"]", "[\"Authorization\"]", "allowed_headers"),
        ("final_silence_ms = 600", "final_silence_ms = 60", "timing"),
    ] {
        let message = refusal(from, to);
        assert!(message.contains(says), "{to}: {message}");
        assert!(!message.contains("secret"), "{message}");
    }
}
