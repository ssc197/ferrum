//! Put a fake agent program on a test's PATH under another name.

use std::path::Path;

/// Make `dst` run `src`: a symlink on Unix; on Windows a copy named `<dst>.exe`, the name
/// program lookup finds there.
pub fn install(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)
    }
    #[cfg(windows)]
    {
        let mut src = src.as_ref().to_path_buf();
        if src.extension().is_none() {
            src.set_extension("exe");
        }
        std::fs::copy(src, dst.as_ref().with_extension("exe")).map(|_| ())
    }
}
