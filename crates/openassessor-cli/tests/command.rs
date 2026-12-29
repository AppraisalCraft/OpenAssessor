use std::process::Command;

fn openassessor(arguments: &[&str]) -> (Option<i32>, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_openassessor"))
        .args(arguments)
        .env_remove("OPENASSESSOR_TOKEN")
        .env_remove("OPENASSESSOR_PROXY")
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (
        output.status.code(),
        text(output.stdout),
        text(output.stderr),
    )
}

#[test]
fn call_prints_the_reply() {
    let (code, reply, _) = openassessor(&["call", "describe_schema", "--arguments", "{}"]);
    assert_eq!(code, Some(0));
    assert!(reply.contains("lookup_property"), "{reply}");
    let (code, reply, _) = openassessor(&["call", "nothing", "--arguments", "{}"]);
    assert_eq!(code, Some(1));
    assert!(reply.contains("not_found"), "{reply}");
}

#[test]
fn serve_needs_a_token_and_this_computer() {
    let (code, _, error) = openassessor(&["serve"]);
    assert_eq!(code, Some(2));
    assert!(error.contains("--token"), "{error}");
    let (code, _, error) = openassessor(&["serve", "--address", "0.0.0.0:1", "--token", "x"]);
    assert_eq!(code, Some(2));
    assert!(error.contains("loopback"), "{error}");
}
