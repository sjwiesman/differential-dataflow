mod common;

use common::{after, name_at, offset_of, position, CASCADE, SCOPED, TOUR};
use lsp_server::{Connection, Message, Notification, Request, Response};
use serde_json::{json, Value};

/// A server on an in-memory connection, initialized.
struct Session {
    client: Connection,
    server: std::thread::JoinHandle<()>,
    next_id: i32,
}

impl Session {
    fn start() -> (Self, Value) {
        let (server, client) = Connection::memory();
        let server = std::thread::spawn(move || ddp_lsp::server::run(server).unwrap());
        let mut session = Session { client, server, next_id: 1 };
        let init = session.request("initialize", json!({ "capabilities": {} }));
        session.notify("initialized", json!({}));
        (session, init)
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.client.sender.send(Message::Request(Request::new(id.into(), method.into(), params))).unwrap();
        loop {
            if let Message::Response(Response { id: got, result, error }) = self.client.receiver.recv().unwrap() {
                if got == id.into() {
                    assert!(error.is_none(), "{error:?}");
                    return result.unwrap_or(Value::Null);
                }
            }
        }
    }

    fn notify(&self, method: &str, params: Value) {
        self.client.sender.send(Message::Notification(Notification::new(method.into(), params))).unwrap();
    }

    /// Open `text` as `uri`, and return the diagnostics published for it.
    fn open(&self, uri: &str, text: &str) -> Vec<Value> {
        self.notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "ddp", "version": 1, "text": text } }));
        self.diagnostics()
    }

    fn change(&self, uri: &str, text: &str) -> Vec<Value> {
        self.notify("textDocument/didChange", json!({ "textDocument": { "uri": uri, "version": 2 }, "contentChanges": [{ "text": text }] }));
        self.diagnostics()
    }

    fn diagnostics(&self) -> Vec<Value> {
        loop {
            if let Message::Notification(n) = self.client.receiver.recv().unwrap() {
                if n.method == "textDocument/publishDiagnostics" {
                    return n.params["diagnostics"].as_array().unwrap().clone();
                }
            }
        }
    }

    /// The response to `method` at byte `offset` of `text`, open as `uri`.
    fn at(&mut self, method: &str, uri: &str, text: &str, offset: usize, extra: Value) -> Value {
        let mut params = json!({ "textDocument": { "uri": uri }, "position": position(text, offset) });
        params.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
        self.request(method, params)
    }

    fn stop(mut self) {
        self.request("shutdown", Value::Null);
        self.notify("exit", Value::Null);
        self.server.join().unwrap();
    }
}

#[test]
fn a_session_over_the_tour() {
    let (mut s, init) = Session::start();
    assert_eq!(init["capabilities"]["hoverProvider"], json!(true));
    assert_eq!(init["capabilities"]["inlayHintProvider"], json!(true));
    let uri = "file:///tour.ddp";
    assert_eq!(s.open(uri, TOUR), Vec::<Value>::new());

    let hover = s.at("textDocument/hover", uri, TOUR, name_at(TOUR, "let counted "), json!({}));
    assert!(hover["contents"]["value"].as_str().unwrap().contains("let counted : (int, int)"), "{hover}");

    let symbols = s.request("textDocument/documentSymbol", json!({ "textDocument": { "uri": uri } }));
    assert!(symbols.as_array().unwrap().iter().any(|sym| sym["name"] == "reach"));

    // Just after `let counted = edges |`, the pipeline operators.
    let items = s.at("textDocument/completion", uri, TOUR, after(TOUR, "let counted = edges |"), json!({}));
    assert!(items.as_array().unwrap().iter().any(|i| i["label"] == "join" && i["detail"] == "join(other, (k, v, v1) -> (k', v'))"), "{items}");

    // The hints on the `let roots` line: the collection's, then the lambda variable's.
    let roots = offset_of(TOUR, "let roots ");
    let line_end = roots + TOUR[roots..].find('\n').unwrap();
    let range = json!({ "start": position(TOUR, roots), "end": position(TOUR, line_end) });
    let hints = s.request("textDocument/inlayHint", json!({ "textDocument": { "uri": uri }, "range": range }));
    let got: Vec<_> = hints.as_array().unwrap().iter().map(|h| (h["position"].clone(), h["label"].clone(), h["kind"].clone())).collect();
    let roots_end = after(TOUR, "let roots");
    let n_end = after(TOUR, "map((n");
    assert_eq!(got, [(position(TOUR, roots_end), json!(": (int, ())"), json!(1)), (position(TOUR, n_end), json!(": int"), json!(1))]);

    let diags = s.change(uri, &TOUR.replacen("join(edges,", "join(edgs,", 1));
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0]["severity"], json!(1));
    assert_eq!(s.change(uri, TOUR), Vec::<Value>::new());
    s.stop();
}

/// The start of each location in a response.
fn starts(locations: &Value) -> Vec<Value> {
    locations.as_array().unwrap().iter().map(|l| l["range"]["start"].clone()).collect()
}

#[test]
fn definitions_and_references_follow_names_and_paths() {
    let (mut s, _) = Session::start();
    let (tour, scoped, cascade) = ("file:///tour.ddp", "file:///scoped.ddp", "file:///cascade.ddp");
    s.open(tour, TOUR);
    s.open(scoped, SCOPED);
    s.open(cascade, CASCADE);
    let definition = "textDocument/definition";

    // A collection name, and a name in a lambda body, which is its pattern's.
    let edges = s.at(definition, tour, TOUR, after(TOUR, "join("), json!({}));
    assert_eq!(starts(&edges), [position(TOUR, name_at(TOUR, "let edges "))]);
    let lambda = offset_of(TOUR, "filter((_, (_, n, _, _)) -> ((n,");
    let n = s.at(definition, tour, TOUR, lambda + "filter((_, (_, n, _, _)) -> ((".len(), json!({}));
    assert_eq!(starts(&n), [position(TOUR, lambda + "filter((_, (_, ".len())]);

    // Each segment of a path, and a rooted path inside a scope, which names the root's binding.
    let path = offset_of(SCOPED, "cc::labels");
    assert_eq!(starts(&s.at(definition, scoped, SCOPED, path, json!({}))), [position(SCOPED, offset_of(SCOPED, "cc: {"))]);
    let labels = path + "cc::".len();
    assert_eq!(starts(&s.at(definition, scoped, SCOPED, labels, json!({}))), [position(SCOPED, name_at(SCOPED, "set labels "))]);
    let rooted = offset_of(CASCADE, "::children_idx") + "::".len();
    assert_eq!(starts(&s.at(definition, cascade, CASCADE, rooted, json!({}))), [position(CASCADE, name_at(CASCADE, "let children_idx "))]);

    // `labels` is defined once and used twice: in `inner` and in the output's path.
    let all = s.at("textDocument/references", scoped, SCOPED, labels, json!({ "context": { "includeDeclaration": true } }));
    let uses = s.at("textDocument/references", scoped, SCOPED, labels, json!({ "context": { "includeDeclaration": false } }));
    assert_eq!((starts(&all).len(), starts(&uses).len()), (3, 2));
    s.stop();
}
