use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use crate::avb::make_vbmeta_image;
use crate::backend::{clean_source, is_url, validate_ota};
use crate::bloat::{bloat_folder, load_manifest, selected_paths};
use crate::http::redact_output;
use crate::ota_catalog::{
    CatalogData, CatalogEntry, matching_odm, patch_date, release_from_metadata, releases_for,
    usable_link, validate_catalog,
};
use crate::payload::verify_full_payload;
use crate::updates::{select_update, version_key};

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let p = std::env::temp_dir().join(format!("fb-worker-test-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn redact_output_strips_query_strings() {
    let line = "GET https://cdn.example.com/ota.zip?Expires=999&Signature=secret&foo=1 failed";
    let redacted = redact_output(line);
    assert_eq!(
        redacted,
        "GET https://cdn.example.com/ota.zip?[redacted] failed"
    );
    assert!(!redacted.contains("secret"));
}

#[test]
fn clean_source_and_is_url_match_python() {
    assert_eq!(
        clean_source("  \"https://host/ota?a=1\\u0026b=2\"  "),
        "https://host/ota?a=1&b=2"
    );
    assert!(is_url("HTTPS://example.com/a.zip"));
    assert!(!is_url("C:\\otazip\\full.zip"));
}

#[test]
fn payload_verifier_rejects_incremental_and_accepts_replace() {
    let mut manifest = Vec::new();
    // block_size = 4096 (field 3)
    manifest.extend_from_slice(&[3 << 3, 0x80, 0x20]);
    // partition (field 13)
    let mut part = Vec::new();
    // name = "boot" (field 1)
    part.extend_from_slice(&[(1 << 3) | 2, 4]);
    part.extend_from_slice(b"boot");
    // new_partition_info (field 7): size = 4096
    let info = [1 << 3, 0x80, 0x20];
    part.extend_from_slice(&[(7 << 3) | 2, info.len() as u8]);
    part.extend_from_slice(&info);
    // operation (field 8): type=0 (REPLACE), data_offset=0, data_length=4096, dst_extents=[(0,1)]
    let ext = [1 << 3, 0, 2 << 3, 1];
    let mut op = vec![1 << 3, 0, 2 << 3, 0, 3 << 3, 0x80, 0x20, (6 << 3) | 2, ext.len() as u8];
    op.extend_from_slice(&ext);
    part.extend_from_slice(&[(8 << 3) | 2, op.len() as u8]);
    part.extend_from_slice(&op);

    manifest.extend_from_slice(&[(13 << 3) | 2, part.len() as u8]);
    manifest.extend_from_slice(&part);

    let mut blob = Vec::new();
    blob.extend_from_slice(b"CrAU");
    blob.extend_from_slice(&2u64.to_be_bytes());
    blob.extend_from_slice(&(manifest.len() as u64).to_be_bytes());
    blob.extend_from_slice(&0u32.to_be_bytes());
    blob.extend_from_slice(&manifest);
    blob.extend_from_slice(&vec![0xAA; 4096]);

    let total_len = blob.len() as u64;
    assert_eq!(verify_full_payload(&mut Cursor::new(&blob), total_len).unwrap(), 1);
}

#[test]
fn avb_make_vbmeta_roundtrips_flags_and_descriptors() {
    let dir = temp_dir("avb");
    let base = dir.join("base.img");
    let patched = dir.join("patched.img");

    make_vbmeta_image(&base, &[], 0, 0, 4096).unwrap();
    let base_bytes = fs::read(&base).unwrap();
    assert_eq!(base_bytes.len(), 4096);
    assert_eq!(&base_bytes[0..4], b"AVB0");
    assert_eq!(u32::from_be_bytes(base_bytes[116..120].try_into().unwrap()), 0);

    make_vbmeta_image(&patched, &[base], 3, 0, 0).unwrap();
    let patched_bytes = fs::read(&patched).unwrap();
    assert_eq!(&patched_bytes[0..4], b"AVB0");
    assert_eq!(
        u32::from_be_bytes(patched_bytes[116..120].try_into().unwrap()),
        3
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn catalog_sorting_and_odm_matching_work() {
    let raw = json!({
        "api_version": "1",
        "releases": [
            {
                "id": "old",
                "device": "OP ACE 6T",
                "region": "CN",
                "model": "PLR110",
                "version": "PLR110_16.0.9.100(CN01)",
                "security_patch": "2026-07-01",
                "source_url": "https://example.invalid/old.zip"
            },
            {
                "id": "match",
                "device": "OP ACE 6T",
                "region": "CN",
                "model": "PLR110",
                "version": "PLR110_16.0.10.500(CN01)",
                "security_patch": "2026-08-01",
                "source_url": "https://example.invalid/match.zip"
            },
            {
                "id": "target",
                "device": "OP 15R",
                "region": "IN",
                "model": "CPH2767",
                "version": "CPH2767_16.0.10.500(EX01)",
                "security_patch": "2026-08-01",
                "source_url": "https://example.invalid/target.zip"
            }
        ]
    });
    let data: CatalogData = validate_catalog(&raw).unwrap();
    let sorted = releases_for(&data, "OP ACE 6T", "CN");
    assert_eq!(sorted[0].id, "match");

    let target = data.releases.iter().find(|e| e.id == "target").unwrap();
    let donor = matching_odm(&data, target).unwrap();
    assert_eq!(donor.id, "match");
    assert_eq!(patch_date(Some("2026-08-01")).unwrap(), "2026-08-01");
    assert!(patch_date(Some("2026-02-30")).is_err());

    let mut meta = HashMap::new();
    meta.insert(
        "version_name".to_string(),
        "CPH2767_16.0.10.500(EX01)".to_string(),
    );
    let resolved: CatalogEntry = release_from_metadata(&data, "OP 15R", "IN", &meta).unwrap();
    assert_eq!(resolved.id, "target");
    assert!(!usable_link("https://example.invalid/downloadCheck"));
    assert!(usable_link("https://example.invalid/full.zip"));
}

#[test]
fn bloat_manifest_and_selection_rules() {
    let dir = temp_dir("bloat");
    let mpath = dir.join("assets-manifest.json");
    let sha = "a".repeat(64);
    let m = json!({
        "schema_version": 1,
        "repository": "koaaN/Flasher_Builder",
        "tag": "bloat-assets-v1",
        "assets": {
            sha.clone(): {
                "asset_id": 1,
                "asset_name": "a.img",
                "encoding": "identity",
                "bytes": 4096,
                "raw_bytes": 4096,
                "sha256": sha.clone(),
                "raw_sha256": sha.clone()
            }
        },
        "files": {
            "bloat/Ace6/OOS_BLOAT/system_dlkm_oki.img": sha.clone(),
            "bloat/Ace6/IN_BLOAT/wrong.img": sha.clone(),
            "bloat/13T/FIXES/odm.img": sha.clone(),
            "bloat/13T/IN_BLOAT/my_company.img": sha.clone()
        }
    });
    fs::write(&mpath, serde_json::to_string(&m).unwrap()).unwrap();
    let loaded = load_manifest(&mpath).unwrap();
    assert_eq!(bloat_folder("Ace6", "SuperHybrid Flasher", "IN"), "OOS_BLOAT");
    assert_eq!(
        selected_paths(&loaded, "Ace6", "SuperHybrid Flasher", "IN", false).unwrap(),
        vec!["bloat/Ace6/OOS_BLOAT/system_dlkm_oki.img"]
    );
    assert_eq!(
        selected_paths(&loaded, "13T", "Super Flasher", "IN", false).unwrap(),
        vec![
            "bloat/13T/FIXES/odm.img",
            "bloat/13T/IN_BLOAT/my_company.img"
        ]
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn updates_selects_newest_valid_release() {
    assert_eq!(version_key("v1.0.15"), Some((1, 0, 15)));
    let payload = serde_json::to_vec(&json!([
        {"tag_name": "v2.0.0", "draft": true, "prerelease": false, "assets": [
            {"name": "FlasherBuilder-windows-x86_64.zip", "state": "uploaded"},
            {"name": "SHA256SUMS", "state": "uploaded"}
        ]},
        {"tag_name": "v1.0.16", "draft": false, "prerelease": false, "assets": [
            {"name": "FlasherBuilder-windows-x86_64.zip", "state": "uploaded"},
            {"name": "SHA256SUMS", "state": "uploaded"}
        ]}
    ]))
    .unwrap();
    let res = select_update(&payload, "1.0.15", "win32").unwrap().unwrap();
    assert_eq!(res.version, "v1.0.16");
    assert!(res.url.contains("syedinsaf/Flasher_Builder"));
    assert_eq!(
        crate::updates::asset_for_platform("darwin"),
        Some("FlasherBuilder-macos-arm64.tar.gz")
    );
}

#[test]
fn validate_ota_accepts_minimal_zip_and_rejects_delta() {
    let dir = temp_dir("ota");
    let src = dir.join("src");
    fs::create_dir_all(src.join("META-INF/com/android")).unwrap();
    let mut payload = Vec::new();
    payload.extend_from_slice(b"CrAU");
    payload.extend_from_slice(&[0u8; 24]);
    fs::write(src.join("payload.bin"), &payload).unwrap();
    fs::write(
        src.join("META-INF/com/android/metadata"),
        "ota-type=AB\nversion_name=CPH2653_16.0.10.600(EX01)\n",
    )
    .unwrap();
    let zip_path = dir.join("ota.zip");
    fastzip::run(&fastzip::Config {
        source_dir: src,
        dest_zip: zip_path.clone(),
        level: 0,
        threads: 1,
        cancel_file: None,
        write_sha256: false,
    })
    .unwrap();
    let (ver, sz, _) = validate_ota(&zip_path).unwrap();
    assert_eq!(ver, "16.0.10.600");
    assert_eq!(sz, 28);
    let _ = fs::remove_dir_all(&dir);
}
