use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

const CLI_BIN: &str = env!("CARGO_BIN_EXE_quicshare-cli");

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn child_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child still present")
    }

    fn wait(&mut self) -> std::process::ExitStatus {
        self.0
            .take()
            .expect("child still present")
            .wait()
            .expect("wait")
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

fn cli_cmd(data_dir: &std::path::Path, name: &str) -> Command {
    let mut cmd = Command::new(CLI_BIN);
    cmd.arg("--data-dir")
        .arg(data_dir)
        .arg("--key-store")
        .arg("file")
        .arg("--name")
        .arg(name);
    cmd
}

fn read_kv(reader: &mut BufReader<std::process::ChildStdout>, key: &str) -> String {
    let prefix = format!("{key}=");
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read stdout line");
        assert!(n > 0, "EOF before finding `{prefix}`");
        if let Some(val) = line.trim_end().strip_prefix(&prefix) {
            return val.to_owned();
        }
    }
}

fn wrong_code(correct: &str) -> String {
    let raw = correct.replace('-', "");
    let num: u32 = raw.parse().expect("numeric code");
    let wrong = (num + 1) % 1_000_000;
    let digits = format!("{wrong:06}");
    format!("{}-{}", &digits[..3], &digits[3..])
}

#[test]
fn two_processes_pair_send_receive_and_remove() {
    let root = tempfile::tempdir().expect("tempdir");
    let data_a = root.path().join("alice");
    let data_b = root.path().join("bob");
    let send_dir = root.path().join("send");
    let recv_dir = root.path().join("recv");
    fs::create_dir_all(&send_dir).expect("mkdir send");

    // 1. Process A starts a pairing offer.
    let mut offer_proc = ChildGuard::new(
        cli_cmd(&data_a, "Alice")
            .args(["pair", "--bind", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn pair offer"),
    );
    let mut offer_out = BufReader::new(offer_proc.child_mut().stdout.take().expect("offer stdout"));
    let pair_addr = read_kv(&mut offer_out, "PAIR_ADDR");
    let pair_code = read_kv(&mut offer_out, "PAIR_CODE");

    // 2. Process B tries a wrong code and fails cleanly.
    let bad_join = cli_cmd(&data_b, "Bob")
        .args([
            "pair",
            "--join",
            &pair_addr,
            "--code",
            &wrong_code(&pair_code),
        ])
        .output()
        .expect("run bad join");
    assert!(!bad_join.status.success(), "wrong code must fail");

    // 3. Process B joins with the right code; both processes exit 0.
    let good_join = cli_cmd(&data_b, "Bob")
        .args(["pair", "--join", &pair_addr, "--code", &pair_code])
        .output()
        .expect("run good join");
    assert!(
        good_join.status.success(),
        "good join failed: {}",
        String::from_utf8_lossy(&good_join.stderr)
    );
    assert!(offer_proc.wait().success(), "offer process must exit 0");

    // 4. Both devices list each other.
    let list_a = cli_cmd(&data_a, "Alice")
        .arg("devices")
        .output()
        .expect("devices a");
    let list_b = cli_cmd(&data_b, "Bob")
        .arg("devices")
        .output()
        .expect("devices b");
    assert!(String::from_utf8_lossy(&list_a.stdout).contains("Bob"));
    assert!(String::from_utf8_lossy(&list_b.stdout).contains("Alice"));

    // 5. Process B starts daemon with auto-accept and no mDNS.
    let mut daemon_proc = ChildGuard::new(
        cli_cmd(&data_b, "Bob")
            .args([
                "daemon",
                "--out-dir",
                recv_dir.to_str().expect("utf8 recv"),
                "--bind",
                "127.0.0.1:0",
                "--auto-accept",
                "--no-mdns",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn daemon"),
    );
    let mut daemon_out = BufReader::new(
        daemon_proc
            .child_mut()
            .stdout
            .take()
            .expect("daemon stdout"),
    );
    let listen_addr = read_kv(&mut daemon_out, "LISTEN_ADDR");

    // 6. Process A sends a 2 MiB binary file and a text file.
    let file_bin = send_dir.join("payload.bin");
    let file_txt = send_dir.join("note.txt");
    let payload_bin: Vec<u8> = (0..(2 * 1024 * 1024)).map(|i| (i % 251) as u8).collect();
    fs::write(&file_bin, &payload_bin).expect("write bin");
    fs::write(&file_txt, b"hello from process A").expect("write txt");

    let send_out = cli_cmd(&data_a, "Alice")
        .args([
            "send",
            "Bob",
            file_bin.to_str().expect("utf8 bin"),
            file_txt.to_str().expect("utf8 txt"),
            "--addr",
            &listen_addr,
        ])
        .output()
        .expect("run send");
    assert!(
        send_out.status.success(),
        "send failed: {}",
        String::from_utf8_lossy(&send_out.stderr)
    );

    assert_eq!(
        fs::read(recv_dir.join("payload.bin")).expect("read bin"),
        payload_bin
    );
    assert_eq!(
        fs::read(recv_dir.join("note.txt")).expect("read txt"),
        b"hello from process A"
    );
    for entry in fs::read_dir(&recv_dir).expect("read recv dir") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        assert!(!name.ends_with(".part"), "leftover .part file: {name}");
    }

    daemon_proc.kill_and_wait();

    // 7. Remove Bob and verify Bob is no longer listed or sendable.
    let remove_out = cli_cmd(&data_a, "Alice")
        .args(["remove", "Bob"])
        .output()
        .expect("run remove");
    assert!(remove_out.status.success());

    let list_after = cli_cmd(&data_a, "Alice")
        .arg("devices")
        .output()
        .expect("devices after remove");
    assert!(String::from_utf8_lossy(&list_after.stdout).contains("No paired devices."));

    let send_after = cli_cmd(&data_a, "Alice")
        .args([
            "send",
            "Bob",
            file_txt.to_str().expect("utf8 txt"),
            "--addr",
            &listen_addr,
        ])
        .output()
        .expect("send after remove");
    assert!(!send_after.status.success(), "send after remove must fail");
}
