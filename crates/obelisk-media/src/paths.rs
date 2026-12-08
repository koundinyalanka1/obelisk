use crate::{MediaError, MediaResult};
use std::ffi::{CStr, CString};
const MAX_BYTES: usize = 64 * 1024;

pub(crate) fn safe_basename(name: &str) -> MediaResult<()> {
    if name.len() > 255 {
        return Err(MediaError::Limit);
    }
    if name.is_empty()
        || name.trim_ascii() != name
        || name.ends_with('.')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._-+()[],'".contains(&b))
    {
        return Err(MediaError::Invalid);
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let bytes = stem.as_bytes();
    let device = ["CON", "PRN", "AUX", "NUL"]
        .iter()
        .any(|s| stem.eq_ignore_ascii_case(s));
    let port = bytes.len() == 4
        && bytes[3].is_ascii_digit()
        && (bytes[..3].eq_ignore_ascii_case(b"COM") || bytes[..3].eq_ignore_ascii_case(b"LPT"));
    if device || port {
        return Err(MediaError::Invalid);
    }
    Ok(())
}

fn separator(b: &u8) -> bool {
    matches!(b, b'/' | b'\\')
}

pub(crate) fn parent_prefix(path: &CStr) -> MediaResult<&[u8]> {
    let bytes = path.to_bytes();
    if bytes.len() > MAX_BYTES {
        return Err(MediaError::Limit);
    }
    let end = bytes.iter().rposition(separator).map_or(0, |n| n + 1);
    let (parent, leaf) = bytes.split_at(end);
    if leaf.is_empty() || leaf.contains(&b':') || leaf.contains(&b'#') {
        return Err(MediaError::Unsupported);
    }
    if bytes.windows(3).any(|w| w == b"://")
        && (parent.ends_with(b"://")
            || leaf.contains(&b'%')
            || bytes.iter().any(|b| matches!(b, b'?' | b'#')))
    {
        return Err(MediaError::Unsupported);
    }
    if (parent.starts_with(b"\\\\") || parent.starts_with(b"//"))
        && parent[2..]
            .split(separator)
            .filter(|p| !p.is_empty())
            .nth(1)
            .is_none()
    {
        return Err(MediaError::Unsupported);
    }
    Ok(parent)
}

pub(crate) fn sibling(parent: &[u8], name: &str) -> MediaResult<CString> {
    let size = parent
        .len()
        .checked_add(name.len() + 1)
        .ok_or(MediaError::Limit)?;
    if size > MAX_BYTES {
        return Err(MediaError::Limit);
    }
    let mut joined = Vec::with_capacity(size);
    joined.extend_from_slice(parent);
    joined.extend_from_slice(name.as_bytes());
    CString::new(joined).map_err(|_| MediaError::Invalid)
}
