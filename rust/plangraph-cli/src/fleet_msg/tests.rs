use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    args: Vec<String>,
    identity: String,
    requests: Vec<Exchange>,
    output: Option<Value>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Exchange {
    query: Option<Vec<(String, String)>>,
    params: Option<Value>,
    response: Value,
}

#[test]
fn fleet_msg_delivery_cli_contract() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../tests/fixtures/fleet-msg-delivery.json")).unwrap();
    for case in cases {
        let command = parse(&case.args).unwrap().unwrap();
        assert_eq!(command.identity("sender"), case.identity);
        let mut exchanges = case.requests.into_iter();
        let result = command.execute(|request| {
            let expected = exchanges.next().expect("unexpected keeper request");
            match request {
                Request::Ack(seq) => assert_eq!(expected.params, Some(json!({"seq": seq}))),
                Request::Messages(query) => assert_eq!(expected.query, Some(query)),
            }
            Ok(expected.response)
        });
        assert!(exchanges.next().is_none());
        if let Some(expected) = case.error {
            assert_eq!(result.unwrap_err(), Failure::Transport(expected));
        } else {
            assert_eq!(result.unwrap(), case.output.unwrap());
        }
    }
}

#[test]
fn fleet_msg_rejects_ambiguous_scope_and_invalid_references() {
    for args in [
        vec!["status", "1"],
        vec!["status", "1", "--local", "--to", "receiver"],
        vec!["status", "1", "--to", ""],
        vec!["status", "bad", "--local"],
        vec!["ack"],
    ] {
        let args: Vec<_> = args.into_iter().map(str::to_owned).collect();
        assert!(matches!(parse(&args), Err(Failure::Refused(_))), "{args:?}");
    }
}
