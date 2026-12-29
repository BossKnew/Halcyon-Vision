//! Portable storage is anchored to the executable, even when a shortcut or
//! an association starts Halcyon in a different working directory.
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::OnceLock,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

pub(crate) fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| env::current_exe().expect("executable path").parent().unwrap().to_owned())
}

pub(crate) fn data() -> PathBuf {
    root().join("data")
}

// Only the Windows shell needs the original Desktop and other known folders.
static USER_PROFILE: OnceLock<Option<OsString>> = OnceLock::new();

pub(crate) fn shell_profile() -> Option<&'static std::ffi::OsStr> {
    USER_PROFILE.get_or_init(|| env::var_os("USERPROFILE")).as_deref()
}

pub(crate) fn runtime(backend: &str) -> PathBuf {
    #[cfg(not(test))]
    let base = root();
    // Test binaries can be nested several directories below the staged player.
    #[cfg(test)]
    let base = Path::new(env!("HALCYON_PROFILE_DIR"));
    base.join("runtime").join(backend)
}

fn check_local(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 => {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "Linked output paths are not supported"))
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn directory(path: PathBuf) -> io::Result<PathBuf> {
    check_local(&path)?;
    fs::create_dir_all(&path)?;
    Ok(path)
}

pub(crate) fn weights() -> io::Result<PathBuf> {
    directory(root().join("weights"))
}

// Called once, before starting media, graphics or worker threads. These
// environment variables belong to this process only.
pub(crate) fn init(simulated: bool) -> io::Result<()> {
    let data = directory(data())?;
    let temp = directory(data.join("temp"))?;
    let cache = directory(data.join("cache"))?;
    let cuda = directory(cache.join("cuda"))?;
    directory(video_cache(simulated))?;
    env::set_current_dir(root())?;
    shell_profile();
    unsafe {
        // Inherited by the local streaming helper and the native libraries.
        // No process-wide settings are saved back to the Windows profile.
        for key in ["TEMP", "TMP", "TMPDIR"] {
            env::set_var(key, &temp);
        }
        for key in ["LOCALAPPDATA", "APPDATA", "USERPROFILE", "HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
            env::set_var(key, &data);
        }
        env::set_var("XDG_CACHE_HOME", &cache);
        env::set_var("CUDA_CACHE_PATH", cuda);
    }
    Ok(())
}

pub(crate) fn video_cache(simulated: bool) -> PathBuf {
    data().join("cache").join(if simulated { "ngx-simulation" } else { "ngx" })
}

// Diagnostic files may be explicitly named, but their existing parent must
// resolve inside this installation, including through junctions.
pub(crate) fn output(path: PathBuf) -> io::Result<PathBuf> {
    let path = root().join(path);
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if path.file_name().is_none_or(|s| s.as_encoded_bytes().contains(&b':'))
        || !parent.canonicalize()?.starts_with(root().canonicalize()?)
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Choose an output path inside the Halcyon folder"));
    }
    check_local(&path)?;
    Ok(path)
}

pub(crate) fn load_or_create(name: &str, default: impl FnOnce() -> String) -> io::Result<String> {
    let path = data().join(name);
    check_local(&path)?;
    match fs::read_to_string(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let contents = default();
            save(name, &contents)?;
            Ok(contents)
        }
        other => other,
    }
}

pub(crate) fn save(name: &str, contents: &str) -> io::Result<()> {
    if Path::new(name).file_name() != Some(name.as_ref()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let dir = directory(data())?;
    write_text(&dir.join(name), contents)
}

pub(crate) fn write_text(path: &Path, contents: &str) -> io::Result<()> {
    write_output(path, |file| file.write_all(contents.as_bytes()))
}

// Recheck at publication time as a directory may have changed during a long
// session. Replace the directory entry instead of truncating a hard-linked file.
pub(crate) fn write_output(path: &Path, write: impl FnOnce(&mut fs::File) -> io::Result<()>) -> io::Result<()> {
    let path = output(path.to_owned())?;
    let mut name = path.file_name().unwrap().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let temp = path.with_file_name(name);
    let mut file = fs::File::create_new(&temp)?;
    let result = write(&mut file);
    drop(file);
    let result = result.and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_paths_are_independent_of_the_launch_directory() {
        assert_eq!(data(), env::current_exe().unwrap().parent().unwrap().join("data"));
        assert_eq!(runtime("ffmpeg"), Path::new(env!("HALCYON_PROFILE_DIR")).join("runtime/ffmpeg"));
        assert!(runtime("intel").is_absolute());
        assert!(video_cache(false).starts_with(data()));
        assert!(video_cache(true).starts_with(data()));
        assert_eq!(output("trace.csv".into()).unwrap(), root().join("trace.csv"));
        assert!(output(root().parent().unwrap().join("report.json")).is_err());
        assert!(output("../report.json".into()).is_err());
        assert!(output("test.log:stream".into()).is_err());
        assert!(save("../outside.ini", "ignored").is_err());
    }

    #[test]
    fn replacing_a_report_never_truncates_a_second_link() {
        let base = root().join(format!("storage-test-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let (a, b) = (base.join("one"), base.join("two"));
        fs::write(&a, "original").unwrap();
        fs::hard_link(&a, &b).unwrap();
        write_text(&b, "new").unwrap();
        assert_eq!(fs::read_to_string(&a).unwrap(), "original");
        assert_eq!(fs::read_to_string(&b).unwrap(), "new");
        fs::remove_file(a).unwrap();
        fs::remove_file(b).unwrap();
        fs::remove_dir(base).unwrap();
    }
}
