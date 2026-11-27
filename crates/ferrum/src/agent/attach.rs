//! Attaching context to a chat message beyond `@`: files and folders dragged from Ferrum's
//! Explorer or dropped from the system's file manager, and images pasted from the
//! clipboard or dropped as files.
//!
//! Rules (the same as `@`, plus what a drop can bring):
//! * a file that looks like it holds secrets (`policy::looks_secret`), one in the editor's
//!   own data or a credential store, or one the user marked sensitive is NOT attached; the
//!   chat says why (the agent can still ask to read it, with a card);
//! * a path outside the open folder is attached but its chip says "outside the folder";
//! * a folder is attached as a reference (Claude Code: `@path`; Codex: "Referenced file");
//! * a WSL window: `\\wsl.localhost\<distro>\…` / `\\wsl$\<distro>\…` becomes the Linux
//!   path of that distribution; any other Windows path is a file the agent (which runs in
//!   the distribution) cannot see: a small text file's CONTENT is attached instead, anything
//!   else is refused with a message;
//! * an image (PNG, JPEG, GIF, WebP) up to [`MAX_IMAGE_BYTES`] is attached as an image
//!   content block, kept in memory only (never written into the folder or anywhere else).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ferrum_gfx::Image;

use super::chat::Attachment;
use crate::workbench::Workbench;

/// Largest image attached: 5 MB, the per-image limit of the Anthropic API that Claude Code
/// sends images to (a larger one would be refused there, after the upload).
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Largest text file whose CONTENT is attached when the agent cannot see the file itself
/// (a Windows file dropped onto a WSL window).
pub const MAX_CONTENT_BYTES: u64 = 256 * 1024;

/// Image types sent as images (by extension and MIME type).
pub const IMAGE_TYPES: [(&str, &str); 5] = [("png", "image/png"), ("jpg", "image/jpeg"), ("jpeg", "image/jpeg"), ("gif", "image/gif"), ("webp", "image/webp")];

/// An attached image: its type, bytes and a thumbnail (PNG only; other types show an icon).
pub struct AttachedImage {
    pub mime: String,
    pub bytes: Vec<u8>,
    pub thumb: Option<Arc<Image>>,
}

impl PartialEq for AttachedImage {
    fn eq(&self, o: &Self) -> bool {
        self.mime == o.mime && self.bytes == o.bytes
    }
}

impl std::fmt::Debug for AttachedImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AttachedImage({}, {} bytes)", self.mime, self.bytes.len())
    }
}

/// `n` bytes in plain words.
fn size(n: usize) -> String {
    if n >= 1 << 20 { format!("{:.1} MB", n as f64 / (1 << 20) as f64) } else { format!("{} KB", n.div_ceil(1024)) }
}

/// An image attachment (`Err`: why not, in plain words).
pub fn image(label: &str, mime: &str, bytes: Vec<u8>) -> Result<Attachment, String> {
    if !IMAGE_TYPES.iter().any(|(_, m)| *m == mime) {
        return Err(format!("{label} was not attached: only PNG, JPEG, GIF and WebP images can be sent."));
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!("{label} was not attached: the image is {}; at most {} can be sent (the limit of the API the agent sends images to).", size(bytes.len()), size(MAX_IMAGE_BYTES)));
    }
    let thumb = (mime == "image/png").then(|| ferrum_gfx::clipimage::png_thumbnail(&bytes, 64)).flatten().and_then(|(w, h, px)| Image::from_rgba(w, h, px));
    Ok(Attachment { label: label.to_string(), image: Some(Arc::new(AttachedImage { mime: mime.into(), bytes, thumb })), ..Default::default() })
}

/// The image MIME type of a file name, if it is one Ferrum sends.
pub fn image_mime(p: &Path) -> Option<&'static str> {
    let ext = p.extension()?.to_string_lossy().to_ascii_lowercase();
    IMAGE_TYPES.iter().find(|(e, _)| *e == ext).map(|(_, m)| *m)
}

/// `\\wsl.localhost\<distro>\a\b` or `\\wsl$\<distro>\a\b` (any case, `\` or `/`) -> `/a/b`
/// when `<distro>` is `distro` (empty `distro`: any).
pub fn wsl_unc_to_linux(p: &str, distro: &str) -> Option<String> {
    let s = p.replace('/', "\\");
    let rest = s.strip_prefix("\\\\")?;
    let (host, rest) = rest.split_once('\\')?;
    if !(host.eq_ignore_ascii_case("wsl.localhost") || host.eq_ignore_ascii_case("wsl$")) {
        return None;
    }
    let (d, rest) = rest.split_once('\\').unwrap_or((rest, ""));
    if !distro.is_empty() && !d.eq_ignore_ascii_case(distro) {
        return None;
    }
    Some(format!("/{}", rest.replace('\\', "/")))
}

/// A Windows path (`C:\…`, `\\server\…`).
fn windows_path(p: &str) -> bool {
    let b = p.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')) || p.starts_with("\\\\")
}

fn name_of(p: &str) -> String {
    p.replace('\\', "/").trim_end_matches('/').rsplit('/').next().unwrap_or(p).to_string()
}

/// Why a path may not be attached (`None`: it may): it looks like it holds secrets, or the
/// agent's read policy refuses it (the editor's own data, a credential store) or would ask
/// about it (a file you marked sensitive, Git internals).
fn refused(wb: &Workbench, p: &Path) -> Option<String> {
    let name = name_of(&p.to_string_lossy());
    if let Some(g) = ferrum_agent::policy::looks_secret(&p.to_string_lossy()) {
        return Some(format!("{name} was not attached: it looks like it holds secrets (`{g}`). The agent can still ask to read it; Ferrum then asks you."));
    }
    let root = super::root(wb)?;
    if super::hostfs::folder_is_remote(wb) {
        // the server's facts of the path: what it really is (a link is judged by its
        // target); not known yet: asked for and attached for now, then checked again
        // before the message is sent ([`recheck`], which fails closed)
        return remote_refusal(wb, p, &root).filter(|w| w != UNKNOWN);
    }
    let mut cfg = super::policy_config_for(wb, &root);
    if let Some(parent) = p.parent().filter(|d| !super::hostfs::within(wb, p, &root) && !d.as_os_str().is_empty()) {
        cfg.roots.push(parent.to_path_buf());
    }
    let policy = ferrum_agent::policy::Policy::new(cfg);
    match policy.check_read(&ferrum_agent::policy::StdFs, p).0 {
        ferrum_agent::policy::Verdict::Allow => None,
        ferrum_agent::policy::Verdict::Deny(why) => Some(format!("{name} was not attached: {why}.")),
        ferrum_agent::policy::Verdict::Ask { title, .. } => Some(format!("{name} was not attached: {}", title.replace("Allow the agent to read", "the agent's read policy asks first for").trim_end_matches('?').to_string() + ".")),
    }
}

/// [`remote_refusal`]'s answer while the server has not reported the path yet.
const UNKNOWN: &str = "\u{0}unknown";

/// A path of a WSL window judged by the server's facts (its real location: a link is judged
/// by its target). The facts not known yet: asked for, and [`UNKNOWN`].
fn remote_refusal(wb: &Workbench, p: &Path, root: &Path) -> Option<String> {
    let name = name_of(&p.to_string_lossy());
    let host = wb.host.label();
    let Some(r) = super::hostfs::remote(wb) else { return Some(format!("{name} was not attached: {host} is not connected.")) };
    let Some(f) = r.facts.get(p) else {
        r.want(std::slice::from_ref(&p.to_path_buf()));
        return Some(UNKNOWN.to_string());
    };
    match &f.located {
        Err(e) => Some(format!("{name} was not attached: {}.", ferrum_agent::policy::reveal(e))),
        Ok(l) => {
            let link = l.meta.is_some_and(|m| m.is_symlink);
            if let Some(g) = ferrum_agent::policy::looks_secret(&l.real.to_string_lossy()) {
                Some(format!("{name} was not attached: it is {} that looks like it holds secrets (`{g}`). The agent can still ask to read it; Ferrum then asks you.", if link { "a link to a file" } else { "a file" }))
            } else if link && !super::hostfs::within(wb, &l.real, root) {
                Some(format!("{name} was not attached: it is a link to {}, outside this folder.", ferrum_agent::policy::reveal(&l.real.to_string_lossy())))
            } else {
                None
            }
        }
    }
}

/// Before a message is sent (a WSL window): an attachment the server has meanwhile
/// reported as a link to a secret / out of the folder is not sent; one it has still not
/// reported is not sent either (fail closed). `Some(why)` for the chat's notice.
pub fn recheck(wb: &Workbench, a: &Attachment) -> Option<String> {
    if !super::hostfs::folder_is_remote(wb) || a.image.is_some() || a.text.is_some() {
        return None;
    }
    let root = super::root(wb)?;
    match remote_refusal(wb, &a.path, &root)? {
        w if w == UNKNOWN => Some(format!("{} was not sent: Ferrum could not check it on {} yet. Send it again in a moment.", a.label, wb.host.label())),
        w => Some(w.replace("was not attached", "was not sent")),
    }
}

/// What a dropped path becomes. `Err`: the message the chat shows.
pub fn dropped(wb: &Workbench, p: &Path) -> Result<Attachment, String> {
    let spelled = p.to_string_lossy().into_owned();
    let remote = super::hostfs::folder_is_remote(wb);
    // the path the agent sees, and the one this machine can read
    let (agent_path, local): (PathBuf, PathBuf) = if remote {
        let distro = wb.host.remote().map(|r| r.distro.clone()).unwrap_or_default();
        match wsl_unc_to_linux(&spelled, &distro) {
            Some(l) => (PathBuf::from(l), p.to_path_buf()),
            None if windows_path(&spelled) => return windows_file_content(wb, p, &spelled),
            // a path of the remote host itself (a drag from Ferrum's Explorer, a script)
            None => (p.to_path_buf(), p.to_path_buf()),
        }
    } else {
        (p.to_path_buf(), p.to_path_buf())
    };
    let name = name_of(&spelled);
    // a name that would break out of its `@` reference or add lines to the message
    if let Err(why) = ferrum_agent::bridge::claude::prompt::mention(&agent_path.to_string_lossy()) {
        return Err(format!("{} was not attached: {why}. Rename it to attach it.", ferrum_agent::policy::reveal(&name)));
    }
    // an image file: its bytes, read here
    if let Some(mime) = image_mime(&agent_path) {
        if let Some(why) = refused(wb, &agent_path) {
            return Err(why);
        }
        let bytes = read_capped(&local, MAX_IMAGE_BYTES as u64 + 1).or_else(|| (local != agent_path).then(|| read_capped(&agent_path, MAX_IMAGE_BYTES as u64 + 1)).flatten());
        if let Some(b) = bytes {
            return image(&name, mime, b);
        }
    }
    if let Some(why) = refused(wb, &agent_path) {
        return Err(why);
    }
    let dir = std::fs::metadata(&local).map(|m| m.is_dir()).ok().or_else(|| super::hostfs::info(wb, &agent_path).filter(|i| i.exists).map(|i| i.is_dir)).unwrap_or(false);
    let outside = super::root(wb).is_none_or(|r| !super::hostfs::within(wb, &agent_path, &r));
    Ok(Attachment { label: if dir { format!("{name}/") } else { name }, path: agent_path, dir, outside, ..Default::default() })
}

/// A Windows file dropped onto a WSL window: the agent runs in the distribution and cannot
/// see it. A small text file's content is attached (read here); anything else is refused.
fn windows_file_content(wb: &Workbench, p: &Path, spelled: &str) -> Result<Attachment, String> {
    let name = name_of(spelled);
    let where_ = wb.host.remote().map(|r| r.distro_or_default()).unwrap_or_else(|| "WSL".into());
    if let Some(mime) = image_mime(p)
        && let Some(b) = read_capped(p, MAX_IMAGE_BYTES as u64 + 1)
    {
        return image(&name, mime, b);
    }
    if let Some(g) = ferrum_agent::policy::looks_secret(spelled) {
        return Err(format!("{name} was not attached: it looks like it holds secrets (`{g}`)."));
    }
    let cannot = format!("{name} was not attached: the agent runs in {where_} and cannot see {spelled}. Drop a file from the WSL folder, or a text file under {} KB (its content is attached).", MAX_CONTENT_BYTES / 1024);
    let Some(bytes) = read_capped(p, MAX_CONTENT_BYTES + 1).filter(|b| b.len() as u64 <= MAX_CONTENT_BYTES) else { return Err(cannot) };
    let Ok(text) = String::from_utf8(bytes) else { return Err(cannot) };
    if text.contains('\0') {
        return Err(cannot);
    }
    Ok(Attachment { label: format!("{name} (content)"), path: PathBuf::from(spelled), text: Some(text), outside: true, ..Default::default() })
}

/// At most `max` bytes of a regular file on THIS machine (a file the user dropped from the
/// system's file manager lives here, also in a WSL window).
fn read_capped(p: &Path, max: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    std::fs::metadata(p).ok().filter(|m| m.is_file())?;
    let mut out = Vec::new();
    std::fs::File::open(p).ok()?.take(max).read_to_end(&mut out).ok()?;
    Some(out)
}

/// Standard base64 (an image block's `data`).
pub fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_paths_and_base64() {
        assert_eq!(wsl_unc_to_linux("\\\\wsl.localhost\\Ubuntu\\home\\me\\a.rs", "Ubuntu").as_deref(), Some("/home/me/a.rs"));
        assert_eq!(wsl_unc_to_linux("\\\\WSL$\\ubuntu\\home\\me", "Ubuntu").as_deref(), Some("/home/me"));
        assert_eq!(wsl_unc_to_linux("//wsl.localhost/Ubuntu/x", "").as_deref(), Some("/x"));
        assert_eq!(wsl_unc_to_linux("\\\\wsl.localhost\\Debian\\x", "Ubuntu"), None, "another distribution");
        assert_eq!(wsl_unc_to_linux("C:\\Users\\me\\a.txt", "Ubuntu"), None);
        assert!(windows_path("C:\\Users\\me") && windows_path("\\\\server\\share\\x") && !windows_path("/home/me"));
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(image_mime(Path::new("a/B.PNG")), Some("image/png"));
        assert_eq!(image_mime(Path::new("a.tiff")), None);
        assert!(image("x.png", "image/png", vec![0; MAX_IMAGE_BYTES + 1]).unwrap_err().contains("at most 5.0 MB"));
        assert!(image("x.bmp", "image/bmp", vec![1]).is_err());
    }
}
