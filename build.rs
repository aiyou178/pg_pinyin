#[allow(dead_code)]
#[path = "src/frozen_dict.rs"]
mod frozen_dict;

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=sql/data/pinyin_mapping.csv");
    println!("cargo:rerun-if-changed=sql/data/pinyin_words.csv");
    println!("cargo:rerun-if-changed=sql/data/pinyin_token.csv");
    println!("cargo:rerun-if-changed=src/frozen_dict.rs");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));

    let mapping_csv = fs::read_to_string(manifest_dir.join("sql/data/pinyin_mapping.csv"))
        .expect("read sql/data/pinyin_mapping.csv");
    let words_csv = fs::read_to_string(manifest_dir.join("sql/data/pinyin_words.csv"))
        .expect("read sql/data/pinyin_words.csv");
    let token_csv = fs::read_to_string(manifest_dir.join("sql/data/pinyin_token.csv"))
        .expect("read sql/data/pinyin_token.csv");

    let digest = frozen_dict::sha256_hex(&[
        mapping_csv.as_bytes(),
        b"\0",
        words_csv.as_bytes(),
        b"\0",
        token_csv.as_bytes(),
    ]);
    fs::write(
        out_dir.join("embedded_dict_digest.rs"),
        format!("pub const EMBEDDED_DICT_DIGEST: &str = \"{digest}\";\n"),
    )
    .expect("write embedded_dict_digest.rs");

    let bundle = frozen_dict::build_frozen_bundle_bytes(&mapping_csv, &words_csv);
    fs::write(out_dir.join("frozen_dict.bin"), bundle).expect("write frozen_dict.bin");
}
