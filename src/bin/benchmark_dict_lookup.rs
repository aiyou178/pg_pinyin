use std::env;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;

use pg_pinyin::frozen_dict::{
    FrozenBundle, FrozenWordHash, build_frozen_bundle_bytes, build_frozen_word_hash_bytes,
};
use pg_pinyin::romanization::{
    CharDictionaryBuilder, CharLookup, WordLookup, WordTrieBuilder, romanize_with_lookup,
};

const DEFAULT_CORPUS: [&str; 24] = [
    "中国银行股份有限公司北京分行营业部",
    "武汉市中心医院后湖院区门诊大楼",
    "广东省东莞市莞城街道办事处",
    "山西省运城市盐湖区解州镇关帝庙",
    "重庆市渝中区解放碑步行街火锅店",
    "西安市长安区天安门广场附近酒店",
    "南京市六合区与北京市朝阳区对比分析",
    "山东省德州市乐陵市农业示范基地",
    "单田芳评书与查良镛武侠小说合集",
    "任正非访谈录与企业技术创新实践",
    "PostgreSQL 19 数据库行锁并发控制与参数调优",
    "高并发系统的负载均衡与回调函数下载量统计",
    "吕梁市绿色旅游景区女儿村攻略",
    "音乐学院乐队乐器演奏会门票预订",
    "上海交通大学徐汇校区图书馆藏书目录",
    "深圳市南山区高新科技园研发中心",
    "杭州市西湖区灵隐寺与雷峰塔游览路线",
    "成都市锦江区春熙路太古里商业广场",
    "广州市番禺区长隆欢乐世界家庭套票",
    "安徽省六安市与蚌埠市高铁时刻表",
    "浙江省乐清市与丽水市生态环境报告",
    "全文检索倒排索引分词器与向量检索架构",
    "只读事务并行扫描与主键冲突排查指南",
    "普通话多音字校对校验和星宿宿舍薄荷",
];

struct Args {
    docs: usize,
    rounds: usize,
    mapping_file: PathBuf,
    words_file: PathBuf,
}

fn parse_args() -> Args {
    let mut docs = 20_000usize;
    let mut rounds = 5usize;
    let mut mapping_file = PathBuf::from("sql/data/pinyin_mapping.csv");
    let mut words_file = PathBuf::from("sql/data/pinyin_words.csv");

    let mut iter = env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--docs" => {
                docs = iter
                    .next()
                    .expect("missing --docs value")
                    .parse()
                    .expect("invalid --docs integer");
            }
            "--rounds" => {
                rounds = iter
                    .next()
                    .expect("missing --rounds value")
                    .parse()
                    .expect("invalid --rounds integer");
            }
            "--mapping" => {
                mapping_file = PathBuf::from(iter.next().expect("missing --mapping value"));
            }
            "--words" => {
                words_file = PathBuf::from(iter.next().expect("missing --words value"));
            }
            other => panic!("unknown argument: {other}"),
        }
    }
    Args {
        docs,
        rounds,
        mapping_file,
        words_file,
    }
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) * 0.5
    }
}

fn run_rounds(
    corpus: &[String],
    rounds: usize,
    chars: CharLookup<'_>,
    words: WordLookup<'_>,
) -> (f64, f64, Vec<String>) {
    let mut samples = Vec::with_capacity(rounds);
    let mut first_outputs = Vec::new();
    for round in 0..rounds {
        let start = Instant::now();
        let mut checksum = 0usize;
        if round == 0 {
            first_outputs.reserve(DEFAULT_CORPUS.len());
        }
        for (idx, doc) in corpus.iter().enumerate() {
            let out = romanize_with_lookup([doc.as_str()], chars, None, words, None);
            checksum = checksum.wrapping_add(out.len());
            if round == 0 && idx < DEFAULT_CORPUS.len() {
                first_outputs.push(out);
            } else {
                black_box(out);
            }
        }
        black_box(checksum);
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let best = samples.iter().copied().fold(f64::INFINITY, f64::min);
    let med = median(&mut samples);
    (best, med, first_outputs)
}

fn main() {
    let args = parse_args();
    let mapping_csv = fs::read_to_string(&args.mapping_file).expect("read mapping csv");
    let words_csv = fs::read_to_string(&args.words_file).expect("read words csv");

    let corpus: Vec<String> = (0..args.docs)
        .map(|i| DEFAULT_CORPUS[i % DEFAULT_CORPUS.len()].to_string())
        .collect();

    // 1. Live heap CharDictionary + WordTrie (mirrors per-backend SPI build).
    let live_build_start = Instant::now();
    let mut char_builder = CharDictionaryBuilder::with_capacity(45_000);
    for line in mapping_csv.lines() {
        if let Some((k, v)) = line.trim_end_matches('\r').split_once(',') {
            char_builder.insert(k, v);
        }
    }
    char_builder.insert(" ", " ");
    let live_chars = char_builder.build();
    let mut word_builder = WordTrieBuilder::with_capacity(200_000);
    for line in words_csv.lines() {
        if let Some((k, v)) = line.trim_end_matches('\r').split_once(',') {
            word_builder.insert(k, v);
        }
    }
    let live_words = word_builder.build();
    let live_build_ms = live_build_start.elapsed().as_secs_f64() * 1000.0;
    let live_heap_bytes = live_chars.byte_size() + live_words.byte_size();

    // 2. Frozen zero-copy bundle (FrozenCharDict + FrozenWordTrie).
    let frozen_bundle_bytes = build_frozen_bundle_bytes(&mapping_csv, &words_csv);
    let frozen_trie_init_start = Instant::now();
    let frozen_bundle = FrozenBundle::from_bytes(&frozen_bundle_bytes);
    let frozen_trie_init_ms = frozen_trie_init_start.elapsed().as_secs_f64() * 1000.0;

    // 3. Frozen zero-copy open-addressed hash (FrozenWordHash + length bitmask).
    let frozen_hash_bytes = build_frozen_word_hash_bytes(&words_csv);
    let frozen_hash_init_start = Instant::now();
    let frozen_hash = FrozenWordHash::from_bytes(&frozen_hash_bytes);
    let frozen_hash_init_ms = frozen_hash_init_start.elapsed().as_secs_f64() * 1000.0;

    let (live_best, live_med, live_out) = run_rounds(
        &corpus,
        args.rounds,
        CharLookup::Live(&live_chars),
        WordLookup::Live(&live_words),
    );
    let (ftrie_best, ftrie_med, ftrie_out) = run_rounds(
        &corpus,
        args.rounds,
        CharLookup::Frozen(frozen_bundle.chars),
        WordLookup::FrozenTrie(frozen_bundle.words),
    );
    let (fhash_best, fhash_med, fhash_out) = run_rounds(
        &corpus,
        args.rounds,
        CharLookup::Frozen(frozen_bundle.chars),
        WordLookup::FrozenHash(frozen_hash),
    );

    assert_eq!(live_out, ftrie_out, "FrozenWordTrie parity mismatch");
    assert_eq!(live_out, fhash_out, "FrozenWordHash parity mismatch");

    println!(
        "{{\"docs\":{},\"rounds\":{},\"parity_verified\":true,\"live_trie\":{{\"init_ms\":{:.3},\"bytes\":{},\"word_bytes\":{},\"best_ms\":{:.3},\"median_ms\":{:.3},\"ns_per_doc\":{:.1}}},\"frozen_trie\":{{\"init_ms\":{:.4},\"bytes\":{},\"word_bytes\":{},\"best_ms\":{:.3},\"median_ms\":{:.3},\"ns_per_doc\":{:.1}}},\"frozen_hash\":{{\"init_ms\":{:.4},\"bytes\":{},\"word_bytes\":{},\"best_ms\":{:.3},\"median_ms\":{:.3},\"ns_per_doc\":{:.1}}}}}",
        args.docs,
        args.rounds,
        live_build_ms,
        live_heap_bytes,
        live_words.byte_size(),
        live_best,
        live_med,
        (live_med * 1_000_000.0) / args.docs as f64,
        frozen_trie_init_ms,
        frozen_bundle_bytes.len(),
        frozen_bundle.words.byte_size(),
        ftrie_best,
        ftrie_med,
        (ftrie_med * 1_000_000.0) / args.docs as f64,
        frozen_hash_init_ms,
        frozen_bundle.chars.byte_size() + frozen_hash_bytes.len(),
        frozen_hash_bytes.len(),
        fhash_best,
        fhash_med,
        (fhash_med * 1_000_000.0) / args.docs as f64,
    );
}
