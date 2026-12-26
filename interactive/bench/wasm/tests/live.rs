mod common;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[test]
fn live_upgrade() {
    let mut server = Command::new(env!("CARGO_BIN_EXE_live"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut stdout = BufReader::new(server.stdout.take().unwrap());
    let mut request = |cmd: &str, body: &[u8], expected: &str| {
        writeln!(stdin, "id {cmd}").unwrap();
        stdin.write_all(body).unwrap();
        stdin.flush().unwrap();
        let mut result = String::new();
        stdout.read_line(&mut result).unwrap();
        assert!(
            result.trim().starts_with(&format!("id {expected}")),
            "{cmd} returned {result}"
        );
        result
    };
    let load = |module: &str, pattern: &str, query: &str| {
        format!(
            r#"import wasm {module}::matches("{pattern}") as flag;
import wasm {module}::version as ver;
import wasm {module}::matches("{pattern}") then "(input,0) eq" as miss;
let logs = input 0 : (int, List(int));
output "out" = logs | map((k,x) -> (k,x call flag));
output "miss" = logs | map((k,x) -> (k,x call miss));
output "versions" = logs | map((k,_) -> (k,() call ver));
{query} end-load
"#
        )
    };
    let v1 = common::guest();
    request("load-wasm v1 frame 3", b"bad", "error");
    request("describe-wasm v1", &[], "error unknown module");
    request(
        &format!("load-wasm bad-name frame {}", v1.len()),
        &v1,
        "error invalid module name",
    );
    request(
        &format!("load-wasm v1 frame {}", v1.len()),
        &v1,
        "ok v1 sha256=",
    );
    request(
        &format!("load-wasm v1 frame {}", v1.len()),
        &v1,
        "ok v1 sha256=",
    );
    request(
        "load invalid begin",
        load("v1", "(", "invalid").as_bytes(),
        "error prepare rejected",
    );
    request(
        "load old begin",
        load("v1", "^cat$", "old").as_bytes(),
        "ok",
    );
    request("feed old 0 1 val=list(99,97,116)", &[], "ok");
    request("seal old 1", &[], "ok");
    request("peek old::out", &[], r#"ok [["1","1",1]]"#);
    request("peek old::miss", &[], r#"ok [["1","0",1]]"#);
    request("peek old::versions", &[], r#"ok [["1","1",1]]"#);
    request("drop-wasm v1", &[], "error module in use");
    // A different valid artifact with an extra custom section.
    let mut v2 = v1.clone();
    v2.extend_from_slice(b"\0\x03\x02v2");
    request(
        &format!("load-wasm v1 frame {}", v2.len()),
        &v2,
        "error name already bound",
    );
    request(
        &format!("load-wasm v2 frame {}", v2.len()),
        &v2,
        "ok v2 sha256=",
    );
    request(
        "load new begin",
        load("v2", "^dog$", "new").as_bytes(),
        "ok",
    );
    request("feed new 0 1 val=list(99,97,116)", &[], "ok");
    request("seal new 1", &[], "ok");
    request("peek new::out", &[], r#"ok [["1","0",1]]"#);
    request("feed old 1 1 val=list(99,97,116) diff=-1", &[], "ok");
    request("seal old 2", &[], "ok");
    request("peek new::miss", &[], r#"ok [["1","1",1]]"#);
    request("peek old::out", &[], "ok []");
    request("peek old::miss", &[], "ok []");
    request("drop old", &[], "ok");
    request("drop-wasm v1", &[], "ok");
    request("peek new::out", &[], r#"ok [["1","0",1]]"#);
    request("exit", &[], "ok");
    assert!(server.wait().unwrap().success());
}
