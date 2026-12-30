//! Puts the Achieve Sync script into DaVinci Resolve.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde_json::json;

const SCRIPT: &str = include_str!("../../resolve/Achieve Sync.py");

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
    let settings = data_folder.join("resolve");
    std::fs::create_dir_all(&scripts)?;
    std::fs::create_dir_all(&settings)?;
    let script = scripts.join("Achieve Sync.py");
    std::fs::write(&script, SCRIPT)?;
    let save = |python: Option<&Path>| -> Result<()> {
        let config = json!({
            "script": script,
            "python": python,
            "ffmpeg": find_tool("ffmpeg"),
            "ffprobe": find_tool("ffprobe"),
        });
        Ok(std::fs::write(settings.join("config.json"), serde_json::to_vec_pretty(&config)?)?)
    };
    // Downloads can take minutes, and the script may be opened before they finish.
    save(find_python().as_deref())?;
    // Up to 0.1.1 the script came in several files.
    for name in ["achieve_match.py", "pov_sync_engine.py"] {
        let _ = std::fs::remove_file(settings.join(name));
    }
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
    save(python.as_deref())?;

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
        _ => format!("{done} Matching audio also needs {}.", missing.join(" and ")),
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
    let winget = dirs::data_local_dir().map(|d| d.join("Microsoft/WinGet"));
    let link = winget.iter().map(|w| w.join("Links").join(&file));
    on_path
        .chain(link)
        .find(|p| p.is_file())
        .or_else(|| find_in_packages(&winget?.join("Packages"), &file))
}

/// winget only makes links with admin rights or in Developer Mode. Without a link the file is in
/// a folder like `Gyan.FFmpeg_Microsoft.Winget.Source_8wekyb3d8bbwe/ffmpeg-8.0-full_build/bin`.
fn find_in_packages(packages: &Path, file: &str) -> Option<PathBuf> {
    let inside = |folder: PathBuf| std::fs::read_dir(folder).into_iter().flatten().flatten();
    inside(packages.into())
        .filter(|p| p.file_name().to_string_lossy().starts_with("Gyan.FFmpeg"))
        .flat_map(|package| inside(package.path()))
        .map(|build| build.path().join("bin").join(file))
        .filter(|p| p.is_file())
        .max()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_ffmpeg_that_winget_made_no_link_for() {
        let packages = std::env::temp_dir().join(format!("packages-{}", crate::random_hex(6)));
        assert_eq!(find_in_packages(&packages, "ffmpeg.exe"), None);
        let bin = packages
            .join("Gyan.FFmpeg_Microsoft.Winget.Source_8wekyb3d8bbwe/ffmpeg-8.0-full_build/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("ffmpeg.exe"), "").unwrap();
        assert_eq!(find_in_packages(&packages, "ffmpeg.exe"), Some(bin.join("ffmpeg.exe")));
        assert_eq!(find_in_packages(&packages, "ffprobe.exe"), None);
        std::fs::remove_dir_all(packages).unwrap();
    }
}
