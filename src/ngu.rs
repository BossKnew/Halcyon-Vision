//! The runtime accepts one canonical, uncompressed v1 ZIP. No extraction,
//! network, ZIP library or source madVR installation is required.
use std::{
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

unsafe extern "C" {
    fn hal_ngu_validate(archive: *const u8, bytes: usize) -> i32;
}

const NAME: &str = "Halcyon-NGU-weights-v1.zip";

fn installed() -> Option<PathBuf> {
    // A desktop launch always uses the installation's own explicit import.
    // Only tests and the command-line simulator can point at a fixture directory.
    if (cfg!(test) || env::args_os().nth(1).is_some_and(|arg| arg == "--simulate"))
        && let Some(dir) = env::var_os("HALCYON_NGU_DIR").filter(|dir| !dir.is_empty())
    {
        return Some(PathBuf::from(dir).join(NAME));
    }
    Some(crate::storage::root().join("weights").join(NAME))
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    // Bound memory even when the selected file is being concurrently modified.
    let mut bytes = Vec::new();
    file.take(1024 * 1024).read_to_end(&mut bytes)?;
    if unsafe { hal_ngu_validate(bytes.as_ptr(), bytes.len()) } == 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

pub(crate) fn load() -> Option<Vec<u8>> {
    read(&installed()?).ok()
}

fn install(source: &Path, destination: &Path) -> io::Result<()> {
    let data = read(source)?;
    let dir = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    // Publish only a fully written verified snapshot. Invalid imports never
    // replace an existing installation, including imports from the same file.
    let temp = dir.join(format!("{}.{}.tmp", NAME, std::process::id()));
    let mut file = fs::File::create_new(&temp)?;
    let result = (|| {
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, destination)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub(crate) fn import(source: &Path) -> io::Result<()> {
    install(source, &crate::storage::weights()?.join(NAME))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_untrusted_zip_without_replacing_old_file() {
        let root = crate::storage::root().join(format!("halcyon-ngu-bad-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let old = root.join(NAME);
        let bad = root.join("bad.zip");
        fs::write(&old, b"preserve").unwrap();
        fs::write(&bad, b"PK\x03\x04../../").unwrap();
        assert_eq!(install(&bad, &old).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&old).unwrap(), b"preserve");
        fs::remove_file(old).unwrap();
        fs::remove_file(bad).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    #[ignore = "Requires HALCYON_NGU_TEST_ZIP"]
    fn only_manual_import_can_restore_deleted_weights() {
        let src = PathBuf::from(env::var_os("HALCYON_NGU_TEST_ZIP").unwrap());
        let dir = crate::storage::root().join(format!("halcyon-ngu-import-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("Halcyon").join("weights").join(NAME);
        let source = dir.join("external.zip");
        fs::copy(&src, &source).unwrap();
        assert!(read(&path).is_err());
        install(&source, &path).unwrap();
        fs::remove_file(&source).unwrap();
        assert!(read(&path).is_ok());
        let mut bytes = read(&path).unwrap();
        bytes[100] ^= 1;
        let bad = dir.join("corrupt.zip");
        fs::write(&bad, &bytes).unwrap();
        assert!(install(&bad, &path).is_err());
        assert!(read(&path).is_ok());
        fs::write(&path, &bytes).unwrap();
        assert!(read(&path).is_err());
        install(&src, &path).unwrap();
        assert_eq!(read(&path).unwrap(), fs::read(&src).unwrap());
        fs::remove_file(bad).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(read(&path).is_err());
        fs::remove_dir(path.parent().unwrap()).unwrap();
        // Removing the entire directory must have the same effect as deleting the ZIP.
        assert!(read(&path).is_err());
        assert!(!path.parent().unwrap().exists());
        install(&src, &path).unwrap();
        assert_eq!(read(&path).unwrap(), fs::read(&src).unwrap());
        fs::remove_file(&path).unwrap();
        fs::remove_dir(path.parent().unwrap()).unwrap();
        fs::remove_dir(dir.join("Halcyon")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
