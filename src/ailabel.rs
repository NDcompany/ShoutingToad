//! What a picture file says about how it was made: the IPTC "digital source type" in its XMP
//! data, and C2PA content credentials.
//!
//! It reports what the file claims. No label does not mean that no AI was used, and the
//! signature inside content credentials is not verified.

use regex::bytes::Regex;
use std::sync::LazyLock;

/// Every label we know is written as an address in this vocabulary, in XMP and in C2PA alike:
/// <https://cv.iptc.org/newscodes/digitalsourcetype/>
// ponytail: plain byte search. It misses compressed XMP (rare in PNG) and compressed C2PA
// manifests, which then show as credentials without a source; parse the boxes if that shows up.
static SOURCE_TYPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)digitalsourcetype/([a-z]{3,60})").unwrap());

/// The type id of a C2PA manifest store (JUMBF description box): "c2pa" and a fixed tail.
const C2PA_STORE: &[u8] = b"c2pa\x00\x11\x00\x10\x80\x00\x00\xaa\x00\x38\x9b\x71";

/// `AI-generated`, `AI-edited`, `Contains AI parts`, `Not AI (<source type>)`,
/// `Content credentials without a source type` or `No label`.
pub fn read(file: &[u8]) -> String {
    let (mut best, mut other) = (None, None);
    for c in SOURCE_TYPE.captures_iter(file) {
        let name = String::from_utf8_lossy(&c[1]).into_owned();
        // A picture can list several steps (taken with a camera, then edited with AI).
        let rank = match name.to_ascii_lowercase().as_str() {
            "trainedalgorithmicmedia" => (3, "AI-generated"),
            "compositewithtrainedalgorithmicmedia" => (2, "AI-edited"),
            "compositesynthetic" => (1, "Contains AI parts"),
            _ => {
                other.get_or_insert(name);
                continue;
            }
        };
        best = best.max(Some(rank));
    }
    match (best, other) {
        (Some((_, label)), _) => label.into(),
        // "composite" and "virtualRecording" may or may not involve AI, by their own definition.
        (None, Some(t)) if matches!(t.as_str(), "composite" | "virtualRecording") => {
            format!("May contain AI ({t})")
        }
        (None, Some(t)) => format!("Not AI ({t})"),
        (None, None) if contains(file, C2PA_STORE) => {
            "Content credentials without a source type".into()
        }
        (None, None) => "No label".into(),
    }
}

/// Whether a label from [`read`] says that AI made or changed the picture.
pub fn is_ai(label: &str) -> bool {
    matches!(label, "AI-generated" | "AI-edited" | "Contains AI parts")
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xmp(t: &str) -> Vec<u8> {
        format!("\u{fffd}PNG<x:xmpmeta><Iptc4xmpExt:DigitalSourceType>http://cv.iptc.org/newscodes/digitalsourcetype/{t}</Iptc4xmpExt:DigitalSourceType></x:xmpmeta>").into_bytes()
    }

    #[test]
    fn labels() {
        for (file, want) in [
            (xmp("trainedAlgorithmicMedia"), "AI-generated"),
            (xmp("compositeWithTrainedAlgorithmicMedia"), "AI-edited"),
            (xmp("compositeSynthetic"), "Contains AI parts"),
            (xmp("digitalCapture"), "Not AI (digitalCapture)"),
            (xmp("composite"), "May contain AI (composite)"),
            (
                [b"\x00\x00jumbjumd".as_slice(), C2PA_STORE].concat(),
                "Content credentials without a source type",
            ),
            (b"a file that talks about c2pa".to_vec(), "No label"),
            (vec![], "No label"),
        ] {
            assert_eq!(read(&file), want);
            assert_eq!(is_ai(want), want.contains("AI") && !want.contains('('));
        }
    }

    #[test]
    fn a_photo_edited_with_ai_counts_as_ai() {
        let both = [
            xmp("digitalCapture"),
            xmp("compositeWithTrainedAlgorithmicMedia"),
        ]
        .concat();
        assert_eq!(read(&both), "AI-edited");
    }
}
