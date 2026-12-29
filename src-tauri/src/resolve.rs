//! Puts the Achieve Sync script into DaVinci Resolve.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde_json::json;

const SCRIPT: &str = include_str!("../../resolve/Achieve Sync.py");
const PARTS: [(&str, &str); 2] = [
    ("achieve_match.py", include_str!("../../resolve/achieve_match.py")),
    ("pov_sync_engine.py", include_str!("../../resolve/pov_sync_engine.py")),
];

fn scripts_folder() -> Option<PathBuf> {
    let base = dirs::data_dir()?;
    Some(if cfg!(windows) {
        base.join("Blackmagic Design/DaVinci Resolve/Support/Fusion/Scripts/Utility")
    } else {
        base.join("DaVinciResolve/Fusion/Scripts/Utility")
    })
}

/// Installs or updates the script. Returns what to tell the user.
pub fn install(data_folder: &Path) -> Result<String> {
    let scripts = scripts_folder().context("Could not find Resolve's scripts folder.")?;
    let parts = data_folder.join("resolve");
    std::fs::create_dir_all(&scripts)?;
    std::fs::create_dir_all(&parts)?;
    for (name, text) in PARTS {
        std::fs::write(parts.join(name), text)?;
    }
    std::fs::write(scripts.join("Achieve Sync.py"), SCRIPT)?;
    // The name it had in 0.1.0.
    let _ = std::fs::remove_file(scripts.join("Achiv Sync.py"));

    let python = find_python().or_else(|| {
        winget("Python.Python.3.13");
        find_python()
    });
    let ffmpeg = find_tool("ffmpeg").or_else(|| {
        winget("Gyan.FFmpeg");
        find_tool("ffmpeg")
    });
    let numpy = python.as_deref().is_some_and(has_numpy);
    let config = json!({ "python": python, "ffmpeg": ffmpeg, "ffprobe": find_tool("ffprobe") });
    std::fs::write(parts.join("config.json"), serde_json::to_vec_pretty(&config)?)?;

    let done = "Installed. Restart Resolve, then use Workspace > Scripts > Achieve Sync.";
    let missing: Vec<&str> = [
        (python.is_none(), "Python 3"),
        (python.is_some() && !numpy, "numpy"),
        (ffmpeg.is_none(), "ffmpeg"),
    ]
    .into_iter()
    .filter_map(|(missing, name)| missing.then_some(name))
    .collect();
    Ok(match missing[..] {
        [] => done.into(),
        // Resolve on Windows can't run the script at all without Python.
        _ if python.is_none() => format!("{done} First install {}.", missing.join(" and ")),
        _ => format!("{done} Precise mode also needs {}.", missing.join(" and ")),
    })
}

fn output(command: &mut Command) -> Option<String> {
    // The AppImage points these at its own libraries, which break the system's Python.
    #[cfg(target_os = "linux")]
    for name in ["LD_LIBRARY_PATH", "LD_PRELOAD", "PYTHONHOME", "PYTHONPATH"] {
        command.env_remove(name);
    }
    crate::hide_console(command);
    let output = command.output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn find_python() -> Option<PathBuf> {
    let print = "import sys; print(sys.executable)";
    let found = if cfg!(windows) {
        // "python" is often a stand-in that opens the Microsoft Store.
        let launcher = output(Command::new("py").args(["-3", "-c", print]));
        launcher.map(PathBuf::from).or_else(|| {
            let folder = dirs::data_local_dir()?.join("Programs/Python");
            let versions = std::fs::read_dir(folder).ok()?.flatten();
            versions.map(|v| v.path().join("python.exe")).filter(|p| p.is_file()).max()
        })
    } else {
        output(Command::new("python3").args(["-c", print])).map(PathBuf::from)
    };
    found.filter(|p| p.is_file())
}

fn has_numpy(python: &Path) -> bool {
    let check = || output(Command::new(python).args(["-c", "import numpy"])).is_some();
    if !check() && cfg!(windows) {
        output(Command::new(python).args(["-m", "pip", "install", "--user", "numpy"]));
    }
    check()
}

fn find_tool(name: &str) -> Option<PathBuf> {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    let path = std::env::var_os("PATH")?;
    let on_path = std::env::split_paths(&path).map(|p| p.join(&file));
    // winget changes PATH only for programs started later.
    let winget = dirs::data_local_dir().map(|d| d.join("Microsoft/WinGet/Links").join(&file));
    on_path.chain(winget).find(|p| p.is_file())
}

fn winget(id: &str) {
    if cfg!(windows) {
        output(Command::new("winget").args([
            "install",
            "-e",
            "--id",
            id,
            "--accept-source-agreements",
            "--accept-package-agreements",
        ]));
    }
}
