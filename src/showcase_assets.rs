use std::collections::HashMap;
use std::sync::OnceLock;

pub const INDEX_PATH: &str = "index.html";

pub struct ShowcaseAsset {
    pub path: &'static str,
    pub bytes: &'static [u8],
}

static ASSETS: &[ShowcaseAsset] = &[
    ShowcaseAsset { path: "index.html", bytes: include_bytes!("../showcase/site/index.html") },
    ShowcaseAsset { path: "timeline.json", bytes: include_bytes!("../showcase/site/timeline.json") },
    ShowcaseAsset { path: "previews_glb/cable_tray_final.glb", bytes: include_bytes!("../showcase/site/previews_glb/cable_tray_final.glb") },
    ShowcaseAsset { path: "previews_glb/cable_tray_v1.glb", bytes: include_bytes!("../showcase/site/previews_glb/cable_tray_v1.glb") },
    ShowcaseAsset { path: "previews_image/final_desk.jpg", bytes: include_bytes!("../showcase/site/previews_image/final_desk.jpg") },
    ShowcaseAsset { path: "previews_image/model_v1.jpg", bytes: include_bytes!("../showcase/site/previews_image/model_v1.jpg") },
    ShowcaseAsset { path: "previews_image/model_v2.jpg", bytes: include_bytes!("../showcase/site/previews_image/model_v2.jpg") },
    ShowcaseAsset { path: "previews_image/print_test.jpg", bytes: include_bytes!("../showcase/site/previews_image/print_test.jpg") },
    ShowcaseAsset { path: "previews_image/sketch.jpg", bytes: include_bytes!("../showcase/site/previews_image/sketch.jpg") },
    ShowcaseAsset { path: "previews_video/model_v1_turn_poster.jpg", bytes: include_bytes!("../showcase/site/previews_video/model_v1_turn_poster.jpg") },
];

pub fn lookup(clean_path: &str) -> Option<&'static ShowcaseAsset> {
    let rel = if clean_path.is_empty() { INDEX_PATH } else { clean_path };
    ASSETS.iter().find(|asset| asset.path == rel)
}

pub fn etag(asset: &ShowcaseAsset) -> &'static str {
    static ETAGS: OnceLock<HashMap<&'static str, String>> = OnceLock::new();
    let etags = ETAGS.get_or_init(|| {
        ASSETS
            .iter()
            .map(|asset| (asset.path, quoted_etag(fnv1a64(asset.bytes))))
            .collect()
    });
    etags.get(asset.path).map(String::as_str).unwrap_or("")
}

fn quoted_etag(hash: u64) -> String {
    use std::fmt::Write as _;
    let mut value = String::new();
    value.push('"');
    value.push('s');
    let _ = write!(value, "{:x}", hash);
    value.push('"');
    value
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assets_are_complete_and_safe() {
        assert!(lookup("").is_some());
        assert!(lookup("index.html").is_some());
        assert!(lookup("previews_image/model_v1.jpg").is_some());
        assert!(lookup("previews_glb/cable_tray_final.glb").is_some());
        assert!(lookup("previews_video/model_v1_turn_poster.jpg").is_some());
        assert!(lookup("does-not-exist.jpg").is_none());
        assert!(lookup("../Cargo.toml").is_none());
        let mut seen = std::collections::HashSet::new();
        for asset in ASSETS {
            assert!(!asset.bytes.is_empty(), "{} should not be empty", asset.path);
            assert!(!asset.path.starts_with('/'), "{} must be relative", asset.path);
            assert!(!asset.path.contains(".."), "{} must not traverse", asset.path);
            assert!(seen.insert(asset.path), "{} duplicated", asset.path);
        }
    }

    #[test]
    fn index_references_are_bundled_or_shared() {
        let index = std::str::from_utf8(lookup("").unwrap().bytes).unwrap();
        for rel in [
            "previews_image/final_desk.jpg",
            "previews_image/model_v1.jpg",
            "previews_image/model_v2.jpg",
            "previews_image/print_test.jpg",
            "previews_image/sketch.jpg",
            "previews_video/model_v1_turn_poster.jpg",
            "previews_glb/cable_tray_v1.glb",
            "previews_glb/cable_tray_final.glb",
        ] {
            assert!(lookup(rel).is_some(), "missing asset {}", rel);
            assert!(index.contains(rel), "index does not reference {}", rel);
        }
        for rel in [
            "three/three.cjs",
            "three/controls/OrbitControls.js",
            "three/loaders/GLTFLoader.js",
            "three/loaders/DRACOLoader.js",
            "three/utils/BufferGeometryUtils.js",
        ] {
            assert!(index.contains(rel), "index does not reference {}", rel);
        }
    }

    #[test]
    fn etag_is_stable_and_quoted() {
        let asset = lookup("index.html").unwrap();
        let tag = etag(asset);
        assert!(tag.starts_with('"'), "unexpected etag {}", tag);
        assert_eq!(tag, etag(asset));
        assert!(tag.as_bytes().get(1) == Some(&b's'));
    }
}
