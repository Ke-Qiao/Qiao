//! Bound both zlib output and reconstructed delta sizes before Git sees an untrusted pack.
use anyhow::{Context, Result, ensure};
use std::ffi::{c_int, c_ulong};

const MAX_PACK: usize = 64 * 1024 * 1024;
const MAX_OBJECTS: u32 = 50_000;
const MAX_INFLATED: usize = 256 * 1024 * 1024;
#[link(name = "z")]
unsafe extern "C" {
    fn uncompress2(
        dest: *mut u8,
        dest_len: *mut c_ulong,
        src: *const u8,
        src_len: *mut c_ulong,
    ) -> c_int;
}

fn byte(data: &mut &[u8]) -> Result<u8> {
    let (b, rest) = data.split_first().context("truncated pack")?;
    *data = rest;
    Ok(*b)
}
fn size(data: &mut &[u8], mut b: u8, mut value: usize, mut shift: u32) -> Result<usize> {
    while b & 0x80 != 0 {
        ensure!(shift < 32, "oversized pack object");
        b = byte(data)?;
        value |= usize::from(b & 0x7f) << shift;
        shift += 7;
    }
    ensure!(value <= MAX_INFLATED, "pack object exceeds size limit");
    Ok(value)
}
fn delta_size(data: &mut &[u8]) -> Result<usize> {
    let b = byte(data)?;
    size(data, b, usize::from(b & 127), 7)
}

fn validate_pack(mut data: &[u8], hash_bytes: usize) -> Result<()> {
    ensure!(
        data.len() >= 12 + hash_bytes && &data[..4] == b"PACK",
        "missing Git pack"
    );
    let version = u32::from_be_bytes(data[4..8].try_into()?);
    let count = u32::from_be_bytes(data[8..12].try_into()?);
    ensure!(
        matches!(version, 2 | 3) && (1..=MAX_OBJECTS).contains(&count),
        "invalid pack version or object count"
    );
    data = &data[12..data.len() - hash_bytes];
    let (mut inflated, mut reconstructed) = (0usize, 0usize);
    for _ in 0..count {
        let b = byte(&mut data)?;
        let kind = (b >> 4) & 7;
        let len = size(&mut data, b, usize::from(b & 15), 4)?;
        inflated += len;
        ensure!(inflated <= MAX_INFLATED, "pack inflation exceeds 256 MiB");
        match kind {
            1..=4 => (),
            6 => {
                let mut offset = byte(&mut data)?;
                for _ in 0..9 {
                    if offset & 128 == 0 {
                        break;
                    }
                    offset = byte(&mut data)?;
                }
                ensure!(offset & 128 == 0, "invalid pack delta offset");
            }
            7 => data = data.get(hash_bytes..).context("truncated delta base")?,
            _ => anyhow::bail!("unknown pack object kind"),
        }
        let mut out = vec![0; len.max(1)];
        let mut capacity = out.len() as c_ulong;
        let mut consumed = data.len() as c_ulong;
        // The two slices cover the exact input and output sizes advertised to zlib.
        let rc = unsafe {
            uncompress2(
                out.as_mut_ptr(),
                &mut capacity,
                data.as_ptr(),
                &mut consumed,
            )
        };
        ensure!(
            rc == 0 && capacity as usize == len && consumed > 0,
            "invalid zlib pack object"
        );
        data = &data[consumed as usize..];
        reconstructed += if kind >= 6 {
            let mut header = &out[..len];
            delta_size(&mut header)?;
            delta_size(&mut header)?
        } else {
            len
        };
        ensure!(
            reconstructed <= MAX_INFLATED,
            "reconstructed pack exceeds 256 MiB"
        );
    }
    ensure!(data.is_empty(), "unexpected trailing pack bytes");
    Ok(())
}

pub(super) fn validate_bundle(bundle: &[u8], base: &str) -> Result<String> {
    ensure!(bundle.len() <= MAX_PACK, "bundle exceeds 64 MiB");
    let end = bundle[..bundle.len().min(8192)]
        .windows(2)
        .position(|b| b == b"\n\n")
        .context("invalid Git bundle header")?;
    let mut lines = std::str::from_utf8(&bundle[..end])?.lines();
    let version = lines.next();
    ensure!(
        matches!(version, Some("# v2 git bundle" | "# v3 git bundle")),
        "unsupported Git bundle version"
    );
    if version == Some("# v3 git bundle") {
        ensure!(
            lines.next()
                == Some(if base.len() == 40 {
                    "@object-format=sha1"
                } else {
                    "@object-format=sha256"
                }),
            "bundle object format mismatch"
        );
    } else {
        ensure!(base.len() == 40, "v2 bundle requires SHA-1 object format");
    }
    let prerequisite = lines
        .next()
        .and_then(|s| s.strip_prefix('-'))
        .and_then(|s| s.split_ascii_whitespace().next());
    ensure!(prerequisite == Some(base), "bundle prerequisite mismatch");
    let (oid, reference) = lines
        .next()
        .and_then(|s| s.split_once(' '))
        .context("missing candidate ref")?;
    ensure!(
        reference == "refs/heads/qiao-candidate"
            && qiao_protocol::hub::hex_of_len(oid, base.len())
            && lines.next().is_none(),
        "unexpected candidate ref or prerequisite"
    );
    validate_pack(&bundle[end + 2..], base.len() / 2)?;
    Ok(oid.to_owned())
}
