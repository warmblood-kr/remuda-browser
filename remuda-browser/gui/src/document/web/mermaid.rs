//! App-owned Markdown diagram loader for the document preview.

use super::{Scripts, MERMAID_FENCE};
use flate2::read::GzDecoder;
use std::{fmt::Write as _, io::Read as _, sync::LazyLock};

pub(super) const QUERY: &str = "remuda-mermaid";

pub(super) fn prepare(body: &mut String) -> Scripts {
    if !body.contains(MERMAID_FENCE) {
        return Scripts::None;
    }
    let mut random = [0; 16];
    if getrandom::fill(&mut random).is_err() {
        return Scripts::None;
    }
    let nonce = remuda::drive::store::sha256_hex(&random);
    write!(
        body,
        "<script nonce=\"{nonce}\" src=\"?{QUERY}\" defer></script>"
    )
    .expect("write to a string");
    Scripts::Mermaid(nonce)
}

pub(super) fn source() -> &'static [u8] {
    static SOURCE: LazyLock<Vec<u8>> = LazyLock::new(|| {
        let browser_asset = include_bytes!("../../../assets/mermaid/mermaid-12.4.0.js.gz");
        let mut bytes = Vec::new();
        GzDecoder::new(browser_asset.as_slice())
            .read_to_end(&mut bytes)
            .expect("bundled Mermaid gzip");
        // Keep the upstream notices in both the native binary and the served script.
        for notice in [
            include_str!("../../../assets/mermaid/LICENSE"),
            include_str!("../../../assets/mermaid/THIRD_PARTY_NOTICES"),
        ] {
            for line in notice.lines() {
                bytes.extend_from_slice(b"\n// ");
                bytes.extend_from_slice(line.as_bytes());
            }
        }
        bytes.extend_from_slice(b"\n");
        bytes.extend_from_slice(include_bytes!("mermaid_preview.js"));
        bytes
    });
    &SOURCE
}
