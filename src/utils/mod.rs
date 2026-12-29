pub mod compression;
pub mod security;

pub(crate) fn private_workspace(prefix: &str) -> std::io::Result<tempfile::TempDir> {
    private_workspace_in(prefix, &std::env::temp_dir())
}

pub(crate) fn private_workspace_in(
    prefix: &str,
    parent: &std::path::Path,
) -> std::io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    let workspace = tempfile::Builder::new().prefix(prefix).tempdir_in(parent)?;
    std::fs::set_permissions(workspace.path(), std::fs::Permissions::from_mode(0o700))?;
    Ok(workspace)
}

pub(crate) fn check_canceled(flag: &std::sync::atomic::AtomicBool) -> std::io::Result<()> {
    if flag.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(std::io::Error::other("Operation canceled"));
    }
    Ok(())
}

pub(crate) struct CancelReader<'a, R>(pub R, pub &'a std::sync::atomic::AtomicBool);

impl<R: std::io::Read> std::io::Read for CancelReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        check_canceled(self.1)?;
        self.0.read(buffer)
    }
}
