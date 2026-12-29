//! 打包白名单的端到端测试：确认非白名单文件不会被打进 zip 或单文件发行版，
//! 且 `tools/verify_release_artifacts.py` 与许可文件随包校验全部通过。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn python_cmd() -> Option<Command> {
    for (prog, args) in [("python", &[][..]), ("py", &["-3"][..])] {
        let ok = Command::new(prog)
            .args(args)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            let mut cmd = Command::new(prog);
            cmd.args(args);
            return Some(cmd);
        }
    }
    None
}

fn run_checked(cmd: &mut Command, limit: Duration) {
    let output = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let mut child = match output {
        Ok(c) => c,
        Err(e) => panic!("failed to spawn {cmd:?}: {e}"),
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                let mut err = String::new();
                if let Some(mut s) = child.stdout.take() {
                    use std::io::Read;
                    let _ = s.read_to_string(&mut out);
                }
                if let Some(mut s) = child.stderr.take() {
                    use std::io::Read;
                    let _ = s.read_to_string(&mut err);
                }
                assert!(status.success(), "command failed ({status}): {out}\n{err}");
                return;
            }
            Ok(None) => {
                if start.elapsed() > limit {
                    let _ = child.kill();
                    panic!("command timed out after {limit:?}: {cmd:?}");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => panic!("wait failed: {e}"),
        }
    }
}

fn make_fixture_tree() -> (TempDir, PathBuf, PathBuf) {
    let unique = format!(
        "arcradar-pack-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let root = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(&root).unwrap();
    let guard = TempDir(root);

    let data = guard.0.join("data");
    std::fs::create_dir_all(data.join("cn")).unwrap();
    std::fs::create_dir_all(data.join("ref")).unwrap();
    std::fs::create_dir_all(data.join("markers")).unwrap();

    std::fs::write(data.join("cn").join("dam.cn"), b"CN-DATA-BYTES").unwrap();
    std::fs::write(data.join("ref").join("dam_0.json"), b"{\"map\":\"dam\"}").unwrap();
    std::fs::write(data.join("ref").join("dam_0.corner"), b"ARC1corners").unwrap();
    std::fs::write(data.join("kinds.json"), b"[]").unwrap();
    std::fs::write(data.join("markers").join("evil.json"), b"{\"bad\":true}").unwrap();
    std::fs::create_dir_all(data.join("cn-raw")).unwrap();
    std::fs::write(data.join("cn-raw").join("fake.txt"), b"raw").unwrap();
    std::fs::write(data.join("manifest.json.tmp"), b"{}").unwrap();
    std::fs::write(data.join(".hidden.json"), b"{}").unwrap();

    std::fs::write(
        data.join("manifest.json"),
        br#"{"version":1,"generated":"2026-12-30T00:00:00Z","attribution":"test","maps":{},"files":[{"path":"cn-raw/fake.txt","bytes":3,"sha256":"0000"}],"seams":{}}"#,
    )
    .unwrap();

    let fake_exe = guard.0.join("fake.exe");
    let mut exe_bytes = b"MZ".to_vec();
    exe_bytes.resize(64 * 1024, 0x5a);
    assert!(!exe_bytes.windows(b"fixture: {}x{}, fixed strip".len()).any(|w| w == b"fixture: {}x{}, fixed strip"));
    let mut f = std::fs::File::create(&fake_exe).unwrap();
    f.write_all(&exe_bytes).unwrap();

    (guard, data, fake_exe)
}

#[test]
fn make_single_packages_only_whitelist_data_and_licenses() {
    let Some(mut py) = python_cmd() else {
        eprintln!("skipping: python not found on PATH");
        return;
    };
    let root = repo_root();
    let (tmp, data, fake_exe) = make_fixture_tree();
    let out_exe = tmp.0.join("out-single.exe");
    let icons_license = root.join("src/arcradar-app/assets/icons/LICENSE-game-icons.txt");

    py.current_dir(&root)
        .arg("tools/make_single.py")
        .arg("--exe")
        .arg(&fake_exe)
        .arg("--data")
        .arg(&data)
        .arg("--out")
        .arg(&out_exe);
    run_checked(&mut py, Duration::from_secs(60));

    let mut verify = python_cmd().expect("python was available a moment ago");
    verify
        .current_dir(&root)
        .arg("tools/verify_release_artifacts.py")
        .arg("--single")
        .arg(&out_exe);
    run_checked(&mut verify, Duration::from_secs(60));

    let bytes = std::fs::read(&out_exe).unwrap();
    assert_eq!(&bytes[bytes.len() - 16..bytes.len() - 8], b"ARCDATA1");
    let zip_len = u64::from_le_bytes(bytes[bytes.len() - 8..].try_into().unwrap()) as usize;
    let zip_slice = &bytes[bytes.len() - 16 - zip_len..bytes.len() - 16];
    let reader = std::io::Cursor::new(zip_slice);
    let mut archive = zip::ZipArchive::new(reader).expect("tail must be a valid zip");
    let mut names = Vec::new();
    for i in 0..archive.len() {
        names.push(archive.by_index(i).unwrap().name().to_string());
    }
    for required in [
        "manifest.json",
        "kinds.json",
        "cn/dam.cn",
        "ref/dam_0.json",
        "ref/dam_0.corner",
        "README.txt",
        "CREDITS-icons.txt",
        "LICENSE-game-icons.txt",
        "THIRD_PARTY_NOTICES.txt",
        "LICENSE",
    ] {
        assert!(names.contains(&required.to_string()), "missing {required} in {names:?}");
        assert!(icons_license.is_file());
    }
    for forbidden in ["markers/evil.json", "cn-raw/fake.txt", "manifest.json.tmp", ".hidden.json"] {
        assert!(!names.contains(&forbidden.to_string()), "{forbidden} must not be packed");
    }
}

#[test]
fn make_zip_ps1_packages_only_whitelist_data_and_licenses() {
    let Some(mut py) = python_cmd() else {
        eprintln!("skipping: python not found on PATH");
        return;
    };
    let root = repo_root();
    let (tmp, data, fake_exe) = make_fixture_tree();
    let out_zip = tmp.0.join("ArcRadar.zip");

    let mut ps = Command::new("powershell");
    ps.current_dir(&root)
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg("tools/make_zip.ps1")
        .arg("-Exe")
        .arg(&fake_exe)
        .arg("-Data")
        .arg(&data)
        .arg("-Out")
        .arg(&out_zip);
    run_checked(&mut ps, Duration::from_secs(120));

    py.current_dir(&root)
        .arg("tools/verify_release_artifacts.py")
        .arg("--zip")
        .arg(&out_zip);
    run_checked(&mut py, Duration::from_secs(60));

    let mut archive = zip::ZipArchive::new(std::fs::File::open(&out_zip).unwrap()).unwrap();
    let mut names = Vec::new();
    for i in 0..archive.len() {
        names.push(archive.by_index(i).unwrap().name().replace('\\', "/"));
    }
    for required in [
        "ArcRadar/arcradar-app.exe",
        "ArcRadar/data/manifest.json",
        "ArcRadar/data/cn/dam.cn",
        "ArcRadar/data/ref/dam_0.corner",
        "ArcRadar/README.txt",
        "ArcRadar/CREDITS-icons.txt",
        "ArcRadar/THIRD_PARTY_NOTICES.txt",
        "ArcRadar/LICENSE",
        "ArcRadar/LICENSE-game-icons.txt",
    ] {
        assert!(names.contains(&required.to_string()), "missing {required} in {names:?}");
    }
    assert!(!names.iter().any(|n| n.contains("evil.json") || n.contains("cn-raw") || n.contains(".tmp")));
}
