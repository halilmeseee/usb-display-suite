//! adb automation: `adb forward tcp:27183 tcp:27183` + launching the Android app.

use std::env;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

pub const ACTIVITY: &str = "com.halil.usbdisplay/.MainActivity";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    /// "device", "unauthorized", "offline", ...
    pub state: String,
}

pub struct Adb {
    exe: PathBuf,
}

impl Adb {
    /// Explicit path → %ADB% → PATH → Android SDK → next to ud-host.exe.
    pub fn locate(explicit: Option<PathBuf>) -> Result<Self> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        candidates.extend(explicit);
        candidates.extend(env::var_os("ADB").map(PathBuf::from));
        if let Some(paths) = env::var_os("PATH") {
            candidates.extend(env::split_paths(&paths).map(|d| d.join("adb.exe")));
        }
        for var in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
            candidates.extend(env::var_os(var).map(|p| PathBuf::from(p).join("platform-tools").join("adb.exe")));
        }
        candidates.extend(
            env::var_os("LOCALAPPDATA")
                .map(|p| PathBuf::from(p).join("Android").join("Sdk").join("platform-tools").join("adb.exe")),
        );
        if let Some(dir) = env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)) {
            candidates.push(dir.join("adb.exe"));
            candidates.push(dir.join("platform-tools").join("adb.exe"));
        }
        let exe = candidates
            .into_iter()
            .find(|p| p.is_file())
            .context("adb.exe bulunamadı (PATH, ANDROID_HOME, %LOCALAPPDATA%\\Android\\Sdk veya --adb)")?;
        let adb = Self { exe };
        adb.start_server()?;
        Ok(adb)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.exe
    }

    fn wait(&self, mut child: std::process::Child, args: &[&str]) -> Result<std::process::ExitStatus> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                bail!("adb {} zaman aşımına uğradı", args.join(" "));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Starts the adb daemon with null stdio, so later commands' pipes are not
    /// inherited (and held open) by the long-lived server process.
    fn start_server(&self) -> Result<()> {
        let args = ["start-server"];
        let child = Command::new(&self.exe)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .with_context(|| format!("{} çalıştırılamadı", self.exe.display()))?;
        let status = self.wait(child, &args)?;
        if !status.success() {
            bail!("adb start-server başarısız: {status}");
        }
        Ok(())
    }

    /// Restarts the adb daemon. After a USB re-enumeration the server sometimes never lists the
    /// device again (stale handle) although Windows shows the ADB interface; a restart fixes it.
    pub fn restart_server(&self) -> Result<()> {
        let _ = self.run(&["kill-server"]);
        self.start_server()
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        let mut child = Command::new(&self.exe)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let out_reader = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stdout.read_to_string(&mut s);
            s
        });
        let err_reader = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        });
        let status = self.wait(child, args)?;
        let out = out_reader.join().unwrap_or_default();
        let err = err_reader.join().unwrap_or_default();
        if !status.success() {
            bail!("adb {} başarısız: {}", args.join(" "), err.trim());
        }
        Ok(out + &err)
    }

    pub fn devices(&self) -> Result<Vec<AdbDevice>> {
        let out = self.run(&["devices"])?;
        Ok(out
            .lines()
            .skip_while(|l| !l.starts_with("List of devices"))
            .skip(1)
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                Some(AdbDevice { serial: it.next()?.to_owned(), state: it.next()?.to_owned() })
            })
            .collect())
    }

    /// Picks the ready device, preferring the USB serial we saw arrive.
    pub fn select_device(&self, hint: Option<&str>) -> Result<Option<String>> {
        let devices = self.devices()?;
        for d in devices.iter().filter(|d| d.state == "unauthorized") {
            log::warn!("{}: USB hata ayıklama izni bekleniyor — tablette 'İzin ver'e dokunun", d.serial);
        }
        let ready: Vec<_> = devices.into_iter().filter(|d| d.state == "device").collect();
        if let Some(h) = hint {
            if let Some(d) = ready.iter().find(|d| d.serial.eq_ignore_ascii_case(h)) {
                return Ok(Some(d.serial.clone()));
            }
        }
        Ok(ready.into_iter().next().map(|d| d.serial))
    }

    pub fn forward(&self, serial: &str) -> Result<()> {
        let port = format!("tcp:{}", ud_protocol::PORT);
        self.run(&["-s", serial, "forward", &port, &port])?;
        Ok(())
    }

    pub fn launch_app(&self, serial: &str) -> Result<()> {
        let out = self.run(&["-s", serial, "shell", "am", "start", "-n", ACTIVITY])?;
        if out.contains("Error") {
            bail!("am start {ACTIVITY}: {}", out.trim());
        }
        Ok(())
    }
}
