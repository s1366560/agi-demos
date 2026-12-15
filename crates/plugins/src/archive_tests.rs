use std::io::Write;

use flate2::write::{DeflateEncoder, GzEncoder};
use flate2::Compression;

use crate::archive::{
    archive_tar::{parse_pax_records, parse_tar_number},
    extract_archive_safe, MAX_ARCHIVE_FILES, MAX_ARCHIVE_FILE_BYTES, MAX_ARCHIVE_HEADERS,
};

fn build_tar_header(name: &str, size: u64, typeflag: u8) -> [u8; 512] {
    let mut hdr = [0u8; 512];
    let name_bytes = name.as_bytes();
    let copy_len = name_bytes.len().min(100);
    hdr[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
    hdr[100..107].copy_from_slice(b"0000644");
    hdr[108..115].copy_from_slice(b"0000000");
    hdr[116..123].copy_from_slice(b"0000000");
    let size_oct = format!("{size:011o}");
    hdr[124..135].copy_from_slice(size_oct.as_bytes());
    hdr[136..147].copy_from_slice(b"00000000000");
    hdr[148..156].fill(b' ');
    hdr[156] = typeflag;
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    let sum: u64 = hdr.iter().map(|b| u64::from(*b)).sum();
    let chk = format!("{sum:06o}\0 ");
    hdr[148..156].copy_from_slice(chk.as_bytes());
    hdr
}

fn build_tar_gz(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
    let mut tar_buf = Vec::new();
    for &(name, typeflag, body) in entries {
        tar_buf.extend_from_slice(&build_tar_header(name, body.len() as u64, typeflag));
        tar_buf.extend_from_slice(body);
        let pad = (512 - (body.len() % 512)) % 512;
        tar_buf.resize(tar_buf.len() + pad, 0);
    }
    tar_buf.resize(tar_buf.len() + 1024, 0);
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&tar_buf).unwrap();
    enc.finish().unwrap()
}

fn crc32(data: &[u8]) -> u32 {
    let mut state = 0xFFFF_FFFFu32;
    for &byte in data {
        let mut c = (state ^ u32::from(byte)) & 0xFF;
        for _ in 0..8 {
            if c & 1 != 0 {
                c = 0xEDB8_8320 ^ (c >> 1);
            } else {
                c >>= 1;
            }
        }
        state = c ^ (state >> 8);
    }
    !state
}

struct ZipSpec<'a> {
    name: &'a str,
    data: &'a [u8],
    method: u16,
    flags: u16,
    ext_attrs: u32,
}

fn build_zip(specs: &[ZipSpec<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();

    for spec in specs {
        let local_offset = out.len() as u32;
        let checksum = crc32(spec.data);
        let comp = if spec.method == 8 {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(spec.data).unwrap();
            enc.finish().unwrap()
        } else {
            spec.data.to_vec()
        };
        let name_b = spec.name.as_bytes();

        // Local file header
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&spec.flags.to_le_bytes());
        out.extend_from_slice(&spec.method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        out.extend_from_slice(&(spec.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(&comp);

        // Central directory header
        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&((3u16 << 8) | 20u16).to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&spec.flags.to_le_bytes());
        cd.extend_from_slice(&spec.method.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&checksum.to_le_bytes());
        cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(spec.data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&spec.ext_attrs.to_le_bytes());
        cd.extend_from_slice(&local_offset.to_le_bytes());
        cd.extend_from_slice(name_b);
    }

    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);

    // EOCD
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(specs.len() as u16).to_le_bytes());
    out.extend_from_slice(&(specs.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn extracts_tar_gz_and_unwraps_single_root_wrapper_including_package_json() {
    let dest = std::env::temp_dir().join(format!("agistack-arch-tgz-{}", uuid::Uuid::new_v4()));
    let bytes = build_tar_gz(&[
        (
            "pkg-wrapper/agistack-plugin.json",
            b'0',
            br#"{"id":"demo"}"#,
        ),
        ("pkg-wrapper/index.js", b'0', b"function handleTool() {}"),
    ]);
    extract_archive_safe(&bytes, &dest).unwrap();
    assert!(dest.join("agistack-plugin.json").is_file());
    assert_eq!(
        std::fs::read_to_string(dest.join("index.js")).unwrap(),
        "function handleTool() {}"
    );
    let _ = std::fs::remove_dir_all(&dest);

    // DSH npm tarball (`package/package.json`) unwraps cleanly too!
    let dest2 = std::env::temp_dir().join(format!("agistack-arch-npm-{}", uuid::Uuid::new_v4()));
    let npm_bytes = build_tar_gz(&[
        ("package/package.json", b'0', br#"{"name":"dsh-demo"}"#),
        ("package/index.js", b'0', b"async function handleTool() {}"),
    ]);
    extract_archive_safe(&npm_bytes, &dest2).unwrap();
    assert!(dest2.join("package.json").is_file());
    assert!(dest2.join("index.js").is_file());
    let _ = std::fs::remove_dir_all(&dest2);
}

#[test]
fn extracts_zip_store_and_deflate_with_crc_verification() {
    let dest = std::env::temp_dir().join(format!("agistack-arch-zip-{}", uuid::Uuid::new_v4()));
    let bytes = build_zip(&[
        ZipSpec {
            name: "wrapper/plugin.json",
            data: br#"{"id":"zip-demo"}"#,
            method: 0,
            flags: 0,
            ext_attrs: 0o100644 << 16,
        },
        ZipSpec {
            name: "wrapper/index.js",
            data: b"async function handleRoute() { return { ok: true }; }",
            method: 8,
            flags: 0,
            ext_attrs: 0o100644 << 16,
        },
    ]);
    extract_archive_safe(&bytes, &dest).unwrap();
    assert!(dest.join("plugin.json").is_file());
    assert!(dest.join("index.js").is_file());
    let _ = std::fs::remove_dir_all(&dest);
}

#[test]
fn rejects_traversal_backslash_symlink_hardlink_device_and_encrypted_zip() {
    let bad_tars = [
        ("../escape.txt", b'0'),
        ("sub/../../escape.txt", b'0'),
        ("/abs/path.txt", b'0'),
        (r"win\backslash.txt", b'0'),
        ("C:drive.txt", b'0'),
        ("sym", b'2'),
        ("hard", b'1'),
        ("chrdev", b'3'),
        ("fifo", b'6'),
    ];
    for (name, flag) in bad_tars {
        let dest = std::env::temp_dir().join(format!("agistack-bad-tar-{}", uuid::Uuid::new_v4()));
        let archive = build_tar_gz(&[(name, flag, b"x")]);
        assert!(
            extract_archive_safe(&archive, &dest).is_err(),
            "tar entry '{name}' (type 0x{flag:02x}) MUST be rejected"
        );
        let _ = std::fs::remove_dir_all(&dest);
    }

    // Encrypted ZIP entry rejected
    let dest = std::env::temp_dir().join(format!("agistack-enc-zip-{}", uuid::Uuid::new_v4()));
    let enc_zip = build_zip(&[ZipSpec {
        name: "secret.js",
        data: b"abc",
        method: 0,
        flags: 0x0001,
        ext_attrs: 0o100644 << 16,
    }]);
    assert!(extract_archive_safe(&enc_zip, &dest).is_err());
    let _ = std::fs::remove_dir_all(&dest);

    // ZIP symlink entry rejected
    let dest2 = std::env::temp_dir().join(format!("agistack-sym-zip-{}", uuid::Uuid::new_v4()));
    let sym_zip = build_zip(&[ZipSpec {
        name: "evil_link",
        data: b"/etc/passwd",
        method: 0,
        flags: 0,
        ext_attrs: 0o120777 << 16,
    }]);
    assert!(extract_archive_safe(&sym_zip, &dest2).is_err());
    let _ = std::fs::remove_dir_all(&dest2);
}

#[test]
fn rejects_decompression_bomb_exceeding_file_cap() {
    let dest = std::env::temp_dir().join(format!("agistack-bomb-{}", uuid::Uuid::new_v4()));
    let oversized = vec![b'A'; (MAX_ARCHIVE_FILE_BYTES as usize) + 4096];
    let archive = build_tar_gz(&[("bomb.bin", b'0', &oversized)]);
    let err = extract_archive_safe(&archive, &dest).unwrap_err();
    assert!(err.contains("size"), "unexpected error: {err}");
    let _ = std::fs::remove_dir_all(&dest);
}

#[test]
fn rejects_malformed_pax_without_panic_and_base256_overflow_or_negative() {
    // Malformed PAX "1 x" previously panicked on slice bounds!
    let mut path = None;
    let mut size = None;
    assert!(parse_pax_records(b"1 x", &mut path, &mut size).is_err());
    assert!(parse_pax_records(b"99999999999999999999 a=b\n", &mut path, &mut size).is_err());
    assert!(parse_pax_records(b"2 \n", &mut path, &mut size).is_err());
    assert!(parse_pax_records(b"10 size=bad\n", &mut path, &mut size).is_err());

    // Base-256 negative (bit 6 set) and upper-3-byte overflow rejected.
    let neg = [0xFFu8; 12];
    assert!(parse_tar_number(&neg).is_err());
    let mut overflow = [0u8; 12];
    overflow[0] = 0x80;
    overflow[3] = 0x01; // non-zero upper byte beyond lowest 8 bytes!
    assert!(parse_tar_number(&overflow).is_err());
    let mut valid_base256 = [0u8; 12];
    valid_base256[0] = 0x80;
    valid_base256[11] = 42;
    assert_eq!(parse_tar_number(&valid_base256).unwrap(), 42);
}

#[test]
fn rejects_u64_max_pax_dir_and_dot_entries_and_tar_dir_pax_header_bombs() {
    // 1. PAX size=u64::MAX on directory or "." entry MUST fail closed without overflow panic!
    let pax_max = format!("{} size={}\n", 6 + u64::MAX.to_string().len() + 1, u64::MAX);
    // Recompute exact PAX length prefix including digits + space + payload.
    let kv = format!("size={}\n", u64::MAX);
    let mut total_len = kv.len() + 2;
    loop {
        let candidate = format!("{total_len} {kv}");
        if candidate.len() == total_len {
            break;
        }
        total_len = candidate.len();
    }
    let pax_rec = format!("{total_len} {kv}");
    assert_ne!(pax_max.len(), 0);

    for (entry_name, entry_type) in [("dir/", b'5'), (".", b'0')] {
        let dest = std::env::temp_dir().join(format!("agistack-u64max-{}", uuid::Uuid::new_v4()));
        let mut tar = Vec::new();
        tar.extend_from_slice(&build_tar_header("pax", pax_rec.len() as u64, b'x'));
        tar.extend_from_slice(pax_rec.as_bytes());
        let pad = (512 - (pax_rec.len() % 512)) % 512;
        tar.resize(tar.len() + pad, 0);
        tar.extend_from_slice(&build_tar_header(entry_name, 0, entry_type));
        tar.resize(tar.len() + 1024, 0);
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&tar).unwrap();
        let gz = enc.finish().unwrap();

        let err = extract_archive_safe(&gz, &dest).unwrap_err();
        assert!(
            err.contains("non-zero size"),
            "expected non-zero size rejection for ({entry_name}, {entry_type}), got: {err}"
        );
        let _ = std::fs::remove_dir_all(&dest);
    }

    // 2. TAR directory bomb (> MAX_ARCHIVE_FILES dirs) rejected!
    let dest_dirs = std::env::temp_dir().join(format!("agistack-tardirs-{}", uuid::Uuid::new_v4()));
    let mut tar_dirs = Vec::new();
    for i in 0..=(MAX_ARCHIVE_FILES + 5) {
        let name = format!("d{i}/");
        tar_dirs.extend_from_slice(&build_tar_header(&name, 0, b'5'));
    }
    tar_dirs.resize(tar_dirs.len() + 1024, 0);
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&tar_dirs).unwrap();
    let gz_dirs = enc.finish().unwrap();
    let err_dirs = extract_archive_safe(&gz_dirs, &dest_dirs).unwrap_err();
    assert!(
        err_dirs.contains("maximum file/directory count"),
        "{err_dirs}"
    );
    let _ = std::fs::remove_dir_all(&dest_dirs);

    // 3. TAR PAX header flood (> MAX_ARCHIVE_HEADERS empty PAX headers) rejected!
    let dest_pax = std::env::temp_dir().join(format!("agistack-tarpax-{}", uuid::Uuid::new_v4()));
    let mut tar_pax = Vec::new();
    let pax_hdr = build_tar_header("p", 0, b'x');
    for _ in 0..=(MAX_ARCHIVE_HEADERS + 5) {
        tar_pax.extend_from_slice(&pax_hdr);
    }
    tar_pax.resize(tar_pax.len() + 1024, 0);
    let mut enc2 = GzEncoder::new(Vec::new(), Compression::default());
    enc2.write_all(&tar_pax).unwrap();
    let gz_pax = enc2.finish().unwrap();
    let err_pax = extract_archive_safe(&gz_pax, &dest_pax).unwrap_err();
    assert!(err_pax.contains("maximum header count"), "{err_pax}");
    let _ = std::fs::remove_dir_all(&dest_pax);
}

#[test]
fn rejects_zip_dir_bomb_zip64_sentinels_and_local_vs_cd_mismatches() {
    // 1. ZIP directory bomb (> MAX_ARCHIVE_FILES dirs) rejected upfront!
    let dest_dirs = std::env::temp_dir().join(format!("agistack-zipdirs-{}", uuid::Uuid::new_v4()));
    let names: Vec<String> = (0..=(MAX_ARCHIVE_FILES + 2))
        .map(|i| format!("d{i}/"))
        .collect();
    let specs: Vec<ZipSpec<'_>> = names
        .iter()
        .map(|n| ZipSpec {
            name: n.as_str(),
            data: b"",
            method: 0,
            flags: 0,
            ext_attrs: 0o040755 << 16,
        })
        .collect();
    let zip_dirs = build_zip(&specs);
    let err_dirs = extract_archive_safe(&zip_dirs, &dest_dirs).unwrap_err();
    assert!(
        err_dirs.contains("maximum file/directory count"),
        "{err_dirs}"
    );
    let _ = std::fs::remove_dir_all(&dest_dirs);

    // 2. ZIP64 sentinel in EOCD rejected!
    let mut zip64 = build_zip(&[ZipSpec {
        name: "a.txt",
        data: b"hi",
        method: 0,
        flags: 0,
        ext_attrs: 0o100644 << 16,
    }]);
    let eocd_start = zip64.len() - 22;
    zip64[eocd_start + 10..eocd_start + 12].copy_from_slice(&0xFFFFu16.to_le_bytes());
    let dest64 = std::env::temp_dir().join(format!("agistack-zip64-{}", uuid::Uuid::new_v4()));
    let err64 = extract_archive_safe(&zip64, &dest64).unwrap_err();
    assert!(err64.contains("ZIP64"), "{err64}");
    let _ = std::fs::remove_dir_all(&dest64);

    // 3. Local header filename mismatch vs Central Directory rejected!
    let mut mismatch_name = build_zip(&[ZipSpec {
        name: "good.txt",
        data: b"hello",
        method: 0,
        flags: 0,
        ext_attrs: 0o100644 << 16,
    }]);
    // Flip first byte of local header filename ("good.txt" -> "xood.txt") at offset 30.
    mismatch_name[30] = b'x';
    let dest_m1 = std::env::temp_dir().join(format!("agistack-zipmm1-{}", uuid::Uuid::new_v4()));
    let err_m1 = extract_archive_safe(&mismatch_name, &dest_m1).unwrap_err();
    assert!(err_m1.contains("filename mismatch"), "{err_m1}");
    let _ = std::fs::remove_dir_all(&dest_m1);

    // 4. Local header encryption flag mismatch vs Central Directory rejected!
    let mut mismatch_flag = build_zip(&[ZipSpec {
        name: "good.txt",
        data: b"hello",
        method: 0,
        flags: 0,
        ext_attrs: 0o100644 << 16,
    }]);
    mismatch_flag[6..8].copy_from_slice(&0x0001u16.to_le_bytes());
    let dest_m2 = std::env::temp_dir().join(format!("agistack-zipmm2-{}", uuid::Uuid::new_v4()));
    let err_m2 = extract_archive_safe(&mismatch_flag, &dest_m2).unwrap_err();
    assert!(err_m2.contains("encrypted"), "{err_m2}");
    let _ = std::fs::remove_dir_all(&dest_m2);

    // 5. Local header compression method mismatch vs Central Directory rejected!
    let mut mismatch_method = build_zip(&[ZipSpec {
        name: "good.txt",
        data: b"hello",
        method: 0,
        flags: 0,
        ext_attrs: 0o100644 << 16,
    }]);
    mismatch_method[8..10].copy_from_slice(&8u16.to_le_bytes());
    let dest_m3 = std::env::temp_dir().join(format!("agistack-zipmm3-{}", uuid::Uuid::new_v4()));
    let err_m3 = extract_archive_safe(&mismatch_method, &dest_m3).unwrap_err();
    assert!(err_m3.contains("method mismatch"), "{err_m3}");
    let _ = std::fs::remove_dir_all(&dest_m3);
}
