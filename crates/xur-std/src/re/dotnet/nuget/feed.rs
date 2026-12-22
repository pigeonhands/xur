//! NuGet's flat-container API and package zips, read with ranged GETs: a
//! package's version list, its zip directory (from the end of the file),
//! and single entries, so an assembly is downloaded without its package.
//! Everything goes through `std::http`'s transport.

use crate::http::transport::{self, HttpRequest};

/// nuget.org's flat container.
pub const NUGET_ORG: &str = "https://api.nuget.org/v3-flatcontainer";

/// The runtime pack implementations come from (their IL is the same on each OS).
pub const DEFAULT_RID: &str = "win-x64";

/// One file in a package's zip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipEntry {
    /// Its name inside the package (`lib/net8.0/Newtonsoft.Json.dll`).
    pub name: String,
    /// 0: stored, 8: deflated.
    pub method: u16,
    pub compressed: u64,
    pub size: u64,
    /// Where its local header is.
    pub offset: u64,
}

fn get(
    url: &str,
    range: Option<(u64, u64)>,
    method: &str,
) -> Result<transport::HttpResponse, String> {
    let mut headers = Vec::new();
    if let Some((from, to)) = range {
        headers.push(("Range".to_string(), format!("bytes={from}-{to}")));
    }
    let resp = transport::send(&HttpRequest {
        method: method.into(),
        url: url.into(),
        headers,
        body: None,
        timeout_secs: 120,
    })?;
    if resp.status >= 400 {
        return Err(format!("{url}: HTTP {}", resp.status));
    }
    Ok(resp)
}

/// Bytes `from..=to` of `url` (a server that ignores the range sends it all).
fn range(url: &str, from: u64, to: u64) -> Result<Vec<u8>, String> {
    let resp = get(url, Some((from, to)), "GET")?;
    if resp.status == 206 {
        return Ok(resp.body);
    }
    let end = usize::try_from(to.saturating_add(1))
        .unwrap_or(usize::MAX)
        .min(resp.body.len());
    Ok(usize::try_from(from)
        .ok()
        .and_then(|from| resp.body.get(from..end))
        .unwrap_or_default()
        .to_vec())
}

/// The package's flat-container URL for `version`.
pub fn nupkg(feed: &str, id: &str, version: &str) -> String {
    let lower = id.to_lowercase();
    let version = version.to_lowercase();
    format!(
        "{}/{lower}/{version}/{lower}.{version}.nupkg",
        feed.trim_end_matches('/')
    )
}

/// Every version of package `id` (oldest first, as the feed lists them);
/// none for a package the feed doesn't have.
pub fn versions(feed: &str, id: &str) -> Result<Vec<String>, String> {
    let url = format!(
        "{}/{}/index.json",
        feed.trim_end_matches('/'),
        id.to_lowercase()
    );
    let resp = transport::send(&HttpRequest {
        method: "GET".into(),
        url: url.clone(),
        headers: Vec::new(),
        body: None,
        timeout_secs: 60,
    })?;
    if resp.status == 404 {
        return Ok(Vec::new());
    }
    if resp.status >= 400 {
        return Err(format!("{url}: HTTP {}", resp.status));
    }
    let index: serde_json::Value =
        serde_json::from_slice(&resp.body).map_err(|e| format!("{url}: {e}"))?;
    Ok(index["versions"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default())
}

/// The newest version in `list` (stable unless `prerelease`; of `major`, if given).
pub fn pick(list: &[String], major: Option<u32>, prerelease: bool) -> Option<String> {
    list.iter()
        .filter(|v| prerelease || !v.contains('-'))
        .filter(|v| major.is_none_or(|m| v.split('.').next() == Some(&m.to_string())))
        .max_by(|a, b| compare_versions(a, b))
        .cloned()
}

/// Compares versions number by number (`10.0.0` after `9.0.1`); a
/// prerelease comes before its release.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let split = |v: &str| {
        let (release, pre) = v
            .split_once('-')
            .map_or((v, None), |(r, p)| (r, Some(p.to_owned())));
        let numbers: Vec<u64> = release.split('.').map(|n| n.parse().unwrap_or(0)).collect();
        (numbers, pre)
    };
    let (na, pa) = split(a);
    let (nb, pb) = split(b);
    na.cmp(&nb).then_with(|| match (pa, pb) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => x.cmp(&y),
    })
}

fn u16_at(d: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([d[at], d[at + 1]])
}

fn u32_at(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}

/// The zip directory of the package at `url`, read from the end of the file.
pub fn directory(url: &str) -> Result<Vec<ZipEntry>, String> {
    let head = get(url, None, "HEAD")?;
    let size: u64 = head
        .header("content-length")
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("{url}: no size"))?;
    let tail_start = size.saturating_sub(65_557);
    let mut tail = range(url, tail_start, size - 1)?;
    let end = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| u32_at(&tail, i) == 0x0605_4b50)
        .ok_or_else(|| format!("{url}: not a zip"))?;
    let count = u16_at(&tail, end + 10) as usize;
    let cd_size = u32_at(&tail, end + 12) as u64;
    let cd_offset = u32_at(&tail, end + 16) as u64;
    if cd_size == 0 {
        return Ok(Vec::new());
    }
    let base = if cd_offset < tail_start {
        tail = range(url, cd_offset, cd_offset + cd_size - 1)?;
        0
    } else {
        (cd_offset - tail_start) as usize
    };
    let mut entries = Vec::with_capacity(count);
    let mut at = base;
    for _ in 0..count {
        if at + 46 > tail.len() || u32_at(&tail, at) != 0x0201_4b50 {
            break;
        }
        let name_len = u16_at(&tail, at + 28) as usize;
        let extra = u16_at(&tail, at + 30) as usize;
        let comment = u16_at(&tail, at + 32) as usize;
        let Some(name) = tail.get(at + 46..at + 46 + name_len) else {
            break;
        };
        let name = String::from_utf8_lossy(name).into_owned();
        entries.push(ZipEntry {
            name,
            method: u16_at(&tail, at + 10),
            compressed: u32_at(&tail, at + 20) as u64,
            size: u32_at(&tail, at + 24) as u64,
            offset: u32_at(&tail, at + 42) as u64,
        });
        at += 46 + name_len + extra + comment;
    }
    Ok(entries)
}

/// The most one entry inflates to; its directory record can say less.
const MAX_ENTRY_SIZE: u64 = 1 << 30;

/// One entry of the package at `url`, uncompressed.
pub fn extract(url: &str, entry: &ZipEntry) -> Result<Vec<u8>, String> {
    let header = range(url, entry.offset, entry.offset + 29)?;
    if header.len() < 30 {
        return Err(format!("{}: short local header", entry.name));
    }
    let start = entry.offset + 30 + u16_at(&header, 26) as u64 + u16_at(&header, 28) as u64;
    if entry.compressed == 0 {
        return Ok(Vec::new());
    }
    let data = range(url, start, start + entry.compressed - 1)?;
    match entry.method {
        0 => Ok(data),
        8 => {
            let limit = usize::try_from(entry.size.min(MAX_ENTRY_SIZE)).unwrap_or(usize::MAX);
            miniz_oxide::inflate::decompress_to_vec_with_limit(&data, limit).map_err(|e| {
                match e.status {
                    miniz_oxide::inflate::TINFLStatus::HasMoreOutput => format!(
                        "{}: inflates to something larger than the {limit} byte(s) allowed for it",
                        entry.name
                    ),
                    // The status alone: the error also carries what was inflated so far.
                    status => format!("{}: {status:?}", entry.name),
                }
            })
        }
        m => Err(format!("{}: zip method {m}", entry.name)),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, PoisonError};

    use super::*;
    use crate::http::transport::{HttpResponse, HttpTransport, TEST_LOCK, set_transport};

    /// A zip of `files` (name, data, deflate?), as a package is.
    fn zip(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut directory = Vec::new();
        for (name, data, deflate) in files {
            let stored = if *deflate {
                miniz_oxide::deflate::compress_to_vec(data, 6)
            } else {
                data.to_vec()
            };
            let method: u16 = if *deflate { 8 } else { 0 };
            let offset = out.len() as u32;
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0]);
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&[0; 8]); // time, date, crc
            out.extend_from_slice(&(stored.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&stored);
            directory.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            directory.extend_from_slice(&[20, 0, 20, 0, 0, 0]);
            directory.extend_from_slice(&method.to_le_bytes());
            directory.extend_from_slice(&[0; 8]);
            directory.extend_from_slice(&(stored.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(data.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(name.len() as u16).to_le_bytes());
            directory.extend_from_slice(&[0; 12]); // extra, comment, disk, attrs
            directory.extend_from_slice(&offset.to_le_bytes());
            directory.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&directory);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    /// Serves `package` at every URL: HEAD with its size, GET with ranges.
    struct Serve(Vec<u8>);

    impl HttpTransport for Serve {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, String> {
            let size = self.0.len();
            if request.method == "HEAD" {
                return Ok(HttpResponse {
                    status: 200,
                    headers: vec![("Content-Length".into(), size.to_string())],
                    ..HttpResponse::default()
                });
            }
            let range = request
                .headers
                .iter()
                .find(|(k, _)| k == "Range")
                .and_then(|(_, v)| v.strip_prefix("bytes="))
                .and_then(|v| v.split_once('-'))
                .map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()));
            Ok(match range {
                Some((from, to)) => HttpResponse {
                    status: 206,
                    body: self.0[from..=to.min(size - 1)].to_vec(),
                    ..HttpResponse::default()
                },
                None => HttpResponse {
                    status: 200,
                    body: self.0.clone(),
                    ..HttpResponse::default()
                },
            })
        }
    }

    #[test]
    fn entries_come_out_of_a_package_by_range() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let big: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let package = zip(&[
            ("lib/net8.0/A.dll", b"stored bytes", false),
            ("ref/net8.0/A.dll", &big, true),
        ]);
        set_transport(Arc::new(Serve(package)));
        let url = "https://feed.test/a/1.0.0/a.1.0.0.nupkg";
        let entries = directory(url).unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["lib/net8.0/A.dll", "ref/net8.0/A.dll"]);
        assert_eq!(entries[1].size, 5000);
        assert_eq!(extract(url, &entries[0]).unwrap(), b"stored bytes");
        assert_eq!(extract(url, &entries[1]).unwrap(), big);
    }

    #[test]
    fn a_directory_record_cut_short_ends_the_list() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut package = zip(&[("lib/net8.0/A.dll", b"stored bytes", false)]);
        // The record's name length says more than the file holds.
        let record = package
            .windows(4)
            .position(|w| w == 0x0201_4b50u32.to_le_bytes())
            .unwrap();
        package[record + 28..record + 30].copy_from_slice(&u16::MAX.to_le_bytes());
        set_transport(Arc::new(Serve(package)));
        let entries = directory("https://feed.test/a/1.0.0/a.1.0.0.nupkg").unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn an_empty_directory_before_the_tail_is_no_entries() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        // A file longer than the tail read, whose end record says the
        // directory is empty and at offset 0.
        let mut package = vec![0u8; 70_000];
        package.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        package.extend_from_slice(&[0; 18]);
        set_transport(Arc::new(Serve(package)));
        let entries = directory("https://feed.test/a/1.0.0/a.1.0.0.nupkg").unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn an_entry_that_inflates_past_its_declared_size_is_an_error() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let zeros = vec![0u8; 1 << 20];
        let package = zip(&[("lib/net8.0/A.dll", &zeros, true)]);
        set_transport(Arc::new(Serve(package)));
        let url = "https://feed.test/a/1.0.0/a.1.0.0.nupkg";
        let mut entries = directory(url).unwrap();
        entries[0].size = 16;
        let error = extract(url, &entries[0]).unwrap_err();
        assert!(error.contains("larger than the 16 byte(s)"), "{error}");
        assert!(error.len() < 200, "{}", error.len());
    }

    #[test]
    fn newest_versions() {
        let list: Vec<String> = ["1.0.0", "10.0.0", "9.0.1", "10.0.1-preview.1"]
            .map(String::from)
            .to_vec();
        assert_eq!(pick(&list, None, false).as_deref(), Some("10.0.0"));
        assert_eq!(pick(&list, None, true).as_deref(), Some("10.0.1-preview.1"));
        assert_eq!(pick(&list, Some(9), false).as_deref(), Some("9.0.1"));
        assert_eq!(
            nupkg(NUGET_ORG, "Newtonsoft.Json", "13.0.3"),
            "https://api.nuget.org/v3-flatcontainer/newtonsoft.json/13.0.3/newtonsoft.json.13.0.3.nupkg"
        );
    }
}
