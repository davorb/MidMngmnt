use mid_term::{HerdrAttachClient, HerdrAttachConfig, Rgb};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// RAII harness for a completely isolated `herdr-core` server in `/tmp`.
/// Never touches the user's real `herdr-core` session or state directories.
struct IsolatedHerdr {
    bin: PathBuf,
    root: PathBuf,
    session: String,
    env: Vec<(String, String)>,
}

impl IsolatedHerdr {
    fn start() -> Option<Self> {
        let cfg = HerdrAttachConfig::default();
        let bin = cfg.resolve_binary().ok()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos();
        // Keep session name short so Unix socket path stays well under sun_path's 107-byte limit.
        let session = format!("mt{:x}{:04x}", std::process::id(), nanos & 0xFFFF);
        let root = std::env::temp_dir().join(&session);

        let state = root.join("state");
        let run = root.join("run");
        let config = root.join("cfg");
        let data = root.join("data");
        std::fs::create_dir_all(&state).ok()?;
        std::fs::create_dir_all(&run).ok()?;
        std::fs::create_dir_all(&config).ok()?;
        std::fs::create_dir_all(&data).ok()?;

        let env = vec![
            ("XDG_STATE_HOME".to_string(), state.display().to_string()),
            ("XDG_RUNTIME_DIR".to_string(), run.display().to_string()),
            ("XDG_CONFIG_HOME".to_string(), config.display().to_string()),
            ("XDG_DATA_HOME".to_string(), data.display().to_string()),
            ("HC_SESSION".to_string(), session.clone()),
        ];

        let harness = Self {
            bin,
            root,
            session,
            env,
        };

        // Ensure isolated server boots cleanly.
        let out = harness.cmd(&["server", "status"]).output().ok()?;
        assert!(
            out.status.success(),
            "failed to boot isolated herdr-core: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(harness)
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(&self.bin);
        c.args(args);
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c.stdin(Stdio::null());
        c
    }

    fn attach_config(&self) -> HerdrAttachConfig {
        HerdrAttachConfig {
            binary_path: Some(self.bin.clone()),
            session: Some(self.session.clone()),
            env_overrides: self.env.clone(),
            cols: 80,
            rows: 24,
            observe: true,
            history: 100,
            ..Default::default()
        }
    }
}

impl Drop for IsolatedHerdr {
    fn drop(&mut self) {
        // Stop ONLY our isolated test server in `/tmp`, never the host server.
        let _ = self.cmd(&["server", "stop"]).output();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn live_herdr_attach_streams_truecolor_and_cursor_positioning() {
    let Some(hc) = IsolatedHerdr::start() else {
        eprintln!("Skipping integration test: herdr-core binary not found");
        return;
    };

    // Spawn a real PTY terminal that outputs:
    //  - row 1, col 1: truecolor green RGB(80, 240, 140) "OK"
    //  - OSC 7501 status sequence (must be stripped cleanly, never leaked)
    //  - row 3, col 5: bold truecolor amber RGB(250, 190, 60) "POS"
    //  - then after a short delay, streams "LIVE_AFTER_ATTACH" on row 5
    let script = concat!(
        "printf '\\033[H\\033[2J",
        "\\033]7501;state=working;msg=testing\\007",
        "\\033[38;2;80;240;140mOK\\033[0m",
        "\\033[3;5H\\033[1;38;2;250;190;60mPOS\\033[0m'; ",
        "sleep 0.5; ",
        "printf '\\033[5;1HLIVE_AFTER_ATTACH\\r\\n'; ",
        "sleep 4"
    );

    let run_out = hc
        .cmd(&["run", "--bg", "--name", "colorterm", "sh", "-c", script])
        .output()
        .expect("spawn herdr-core terminal");
    assert!(
        run_out.status.success(),
        "herdr-core run failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );

    // Give the shell a brief moment to emit the first paint before attaching.
    std::thread::sleep(Duration::from_millis(200));

    let client = HerdrAttachClient::attach("colorterm", hc.attach_config())
        .expect("HerdrAttachClient::attach failed");

    // Wait up to 5 seconds for both the initial paint and the live post-attach output.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let ready = client.with_emulator(|emu| {
            let text = emu.plain_text();
            text.contains("OK") && text.contains("POS") && text.contains("LIVE_AFTER_ATTACH")
        });
        if ready {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Timed out waiting for live terminal stream; current screen:\n{}",
            client.with_emulator(|e| e.plain_text())
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // Verify exact cell characters, attributes, and 24-bit RGB colors!
    client.with_emulator(|emu| {
        let plain = emu.plain_text();
        assert!(
            !plain.contains("7501") && !plain.contains("state=working"),
            "OSC 7501 leaked into terminal text:\n{plain}"
        );

        let rows = emu.visible_rows();

        // Row 0, Col 0..2: "OK" with RGB(80, 240, 140)
        assert_eq!(rows[0][0].ch, 'O');
        assert_eq!(rows[0][0].fg, Rgb::new(80, 240, 140));
        assert_eq!(rows[0][1].ch, 'K');
        assert_eq!(rows[0][1].fg, Rgb::new(80, 240, 140));

        // Row 2, Col 4..7: bold "POS" with RGB(250, 190, 60)
        assert_eq!(rows[2][4].ch, 'P');
        assert_eq!(rows[2][5].ch, 'O');
        assert_eq!(rows[2][6].ch, 'S');
        for (offset, cell) in rows[2][4..7].iter().enumerate() {
            let col = 4 + offset;
            assert!(cell.bold, "expected bold at row 2 col {col}");
            assert_eq!(cell.fg, Rgb::new(250, 190, 60));
        }

        // Row 4, Col 0..17: "LIVE_AFTER_ATTACH"
        let row4: String = rows[4].iter().take(17).map(|c| c.ch).collect();
        assert_eq!(row4, "LIVE_AFTER_ATTACH");
    });

    // Drop the client cleanly and verify the isolated herdr-core server is STILL running!
    drop(client);
    let status_out = hc
        .cmd(&["server", "status"])
        .output()
        .expect("check server status after detach");
    assert!(
        status_out.status.success(),
        "herdr-core server should remain running after client drop"
    );

    // Cleanly kill the test terminal before harness drop.
    let _ = hc.cmd(&["kill", "colorterm"]).output();
}

#[test]
fn live_herdr_attach_interactive_input_and_keys() {
    let Some(hc) = IsolatedHerdr::start() else {
        eprintln!("Skipping integration test: herdr-core binary not found");
        return;
    };

    // Spawn a simple interactive reader that echoes a colored confirmation when it receives input.
    let script = "IFS= read -r line; printf '\\033[38;2;120;220;255mECHO:%s\\033[0m\\r\\n' \"$line\"; sleep 3";
    let run_out = hc
        .cmd(&["run", "--bg", "--name", "echoer", "sh", "-c", script])
        .output()
        .expect("spawn interactive terminal");
    assert!(
        run_out.status.success(),
        "herdr-core run failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    std::thread::sleep(Duration::from_millis(150));

    let mut cfg = hc.attach_config();
    cfg.observe = false;
    let client = HerdrAttachClient::attach("echoer", cfg)
        .expect("HerdrAttachClient::attach interactive failed");

    client
        .send_input(b"HELLO_PTY\r")
        .expect("send_input failed");

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if client.with_emulator(|e| e.plain_text().contains("ECHO:HELLO_PTY")) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Timed out waiting for interactive echo; screen:\n{}",
            client.with_emulator(|e| e.plain_text())
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // Verify colored echo cell RGB(120, 220, 255)
    client.with_emulator(|emu| {
        let found = emu.visible_rows().iter().any(|row| {
            row.windows(4).any(|w| {
                w[0].ch == 'E'
                    && w[1].ch == 'C'
                    && w[2].ch == 'H'
                    && w[3].ch == 'O'
                    && w[0].fg == Rgb::new(120, 220, 255)
            })
        });
        assert!(found, "Expected colored ECHO cells in emulator grid");
    });

    drop(client);
    let _ = hc.cmd(&["kill", "echoer"]).output();
}
