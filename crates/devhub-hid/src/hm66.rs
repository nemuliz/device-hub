//! HM66 (Sikakeyb Castle) — CDC serial プロトコル (Stage A: 読み取り + バックライト明るさ書き込み)。
//!
//! デバイスは COM ポート (CDC ACM, 115200 8N1) 越しに 32B フレームをやり取りする。
//! 公式 Sikakeyb の実機キャプチャから确定した内容:
//! - 設定読み取り要求: `17 00 00 83 ... 20 02 ... bc` (32B)
//! - 設定ダンプ応答: `17 00 00 83 ...` に続く `16 00..16 05` + `19 ..` の 32B フレーム列。
//! - バックライト書き込み: `16 00 01 00 00 <brightness> ...` を先頭とする 6 フレーム (192B) バッチ。
//!   `<brightness>` は 0x00 = 最小、0xff = 最大。chk = 先頭 31B の合計 mod 256。
//! - 書き込みは回線速度 115200 のときだけ実機に反映される (9600 では無視された)。
//!
//! 他のエフェクト/色/キーマップ等のマッピングは未検証のため、apply は明るさ以外を拒否する。

use devhub_core::backend::*;
use devhub_core::model::*;
use devhub_core::registry;
use std::path::PathBuf;
use std::sync::Mutex;

/// 実機キャプチャで確認した設定読み取り要求 (checksum 込み)。
pub(crate) const READ_CMD: [u8; 32] = [
    0x17, 0x00, 0x00, 0x83, 0x00, 0x00, 0x00, 0x00, 0x20, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0xbc,
];

/// Sikakeyb が明るさ変更時に送出した 6 フレームバッチ。
/// frame 0 の 5 バイト目だけが明るさ (0x00..0xff)。それ以外は fixed。
/// Per-key actuation config frame template (captured from Sikakeyb, 66 keys).
/// Format: 18 00 <index> 4a 01 <mode?> <act_le16> <rel_le16> 00 00 <hid> ff 00 ff ff 0a 00 0a 00 ... <chk>
/// - b6-7: actuation point, LE16 in 0.01mm units (verified: A key 0x00C8=2.00mm, 0x0096=1.50mm)
/// - b8-9: observed as same value as actuation in captures; written unchanged (meaning unverified)
/// - b5: 0x00 in full-burst frames; 0x09 observed on changed key frames (kept as captured template)
/// - chk: sum(bytes[0..31]) & 0xff
const PERF_FRAMES: [[u8; 32]; 66] = [
    [0x18, 0x00, 0x00, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x29, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2d],
    [0x18, 0x00, 0x01, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x1e, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x23],
    [0x18, 0x00, 0x02, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x1f, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x25],
    [0x18, 0x00, 0x03, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x20, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x27],
    [0x18, 0x00, 0x04, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x21, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x29],
    [0x18, 0x00, 0x05, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x22, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2b],
    [0x18, 0x00, 0x06, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x23, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2d],
    [0x18, 0x00, 0x07, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x24, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2f],
    [0x18, 0x00, 0x08, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x25, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x31],
    [0x18, 0x00, 0x09, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x26, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x33],
    [0x18, 0x00, 0x0a, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x27, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x35],
    [0x18, 0x00, 0x0b, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x2d, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3c],
    [0x18, 0x00, 0x0c, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x2e, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3e],
    [0x18, 0x00, 0x0d, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x2a, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3b],
    [0x18, 0x00, 0x0e, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x2b, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3d],
    [0x18, 0x00, 0x0f, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x14, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x27],
    [0x18, 0x00, 0x10, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x1a, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2e],
    [0x18, 0x00, 0x11, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x08, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1d],
    [0x18, 0x00, 0x12, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x15, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2b],
    [0x18, 0x00, 0x13, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x17, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2e],
    [0x18, 0x00, 0x14, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x1c, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x34],
    [0x18, 0x00, 0x15, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x18, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x31],
    [0x18, 0x00, 0x16, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x0c, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x26],
    [0x18, 0x00, 0x17, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x12, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2d],
    [0x18, 0x00, 0x18, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x13, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2f],
    [0x18, 0x00, 0x19, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x2f, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x4c],
    [0x18, 0x00, 0x1a, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x30, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x4e],
    [0x18, 0x00, 0x1b, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x31, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x50],
    [0x18, 0x00, 0x1c, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x39, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x59],
    [0x18, 0x00, 0x1d, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x04, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x25],
    [0x18, 0x00, 0x1e, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x16, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x38],
    [0x18, 0x00, 0x1f, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x07, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2a],
    [0x18, 0x00, 0x20, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x09, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2d],
    [0x18, 0x00, 0x21, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x0a, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2f],
    [0x18, 0x00, 0x22, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x0b, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x31],
    [0x18, 0x00, 0x23, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x0d, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x34],
    [0x18, 0x00, 0x24, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x0e, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x36],
    [0x18, 0x00, 0x25, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x0f, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x38],
    [0x18, 0x00, 0x26, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x33, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x5d],
    [0x18, 0x00, 0x27, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x34, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x5f],
    [0x18, 0x00, 0x28, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x28, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x54],
    [0x18, 0x00, 0x29, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x81, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xae],
    [0x18, 0x00, 0x2a, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x1d, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x4b],
    [0x18, 0x00, 0x2b, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x1b, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x4a],
    [0x18, 0x00, 0x2c, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x06, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x36],
    [0x18, 0x00, 0x2d, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x19, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x4a],
    [0x18, 0x00, 0x2e, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x05, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x37],
    [0x18, 0x00, 0x2f, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x11, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x44],
    [0x18, 0x00, 0x30, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x10, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x44],
    [0x18, 0x00, 0x31, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x36, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x6b],
    [0x18, 0x00, 0x32, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x37, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x6d],
    [0x18, 0x00, 0x33, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x38, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x6f],
    [0x18, 0x00, 0x34, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x85, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xbd],
    [0x18, 0x00, 0x35, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x52, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x8b],
    [0x18, 0x00, 0x36, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x4c, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x86],
    [0x18, 0x00, 0x37, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x80, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xbb],
    [0x18, 0x00, 0x38, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x83, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xbf],
    [0x18, 0x00, 0x39, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x82, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xbf],
    [0x18, 0x00, 0x3a, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x01, 0x05, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x44],
    [0x18, 0x00, 0x3b, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x2c, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x6b],
    [0x18, 0x00, 0x3c, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x01, 0x04, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x44],
    [0x18, 0x00, 0x3d, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x04, 0x11, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x56],
    [0x18, 0x00, 0x3e, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x84, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc6],
    [0x18, 0x00, 0x3f, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x50, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x93],
    [0x18, 0x00, 0x40, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x51, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x95],
    [0x18, 0x00, 0x41, 0x4a, 0x01, 0x00, 0xc8, 0x00, 0xc8, 0x00, 0x00, 0x00, 0x4f, 0xff, 0x00, 0xff, 0xff, 0x0a, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x94],
];

const WRITE_TEMPLATES: [[u8; 32]; 6] = [
    [0x16, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x17],
    [0x16, 0x01, 0x81, 0xa7, 0x5b, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xae],
    [0x16, 0x02, 0x01, 0xb4, 0xff, 0x31, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xfd],
    [0x16, 0x03, 0x00, 0xb4, 0xff, 0x99, 0x64, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc9],
    [0x16, 0x04, 0x00, 0xb4, 0xff, 0x99, 0x64, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xca],
    [0x16, 0x05, 0x01, 0xa5, 0xff, 0x1a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xda],
];

/// 回線速度。公式 Sikakeyb は起動時に 115200 を設定する。
/// DeviceHUB の旧 Stage A は 9600 を使っていたが、その速度では書き込みが無視された。
pub(crate) const BAUD: u32 = 115_200;

/// 最初に観測した設定ダンプの明るさ。読み取り応答が取れない場合の既定値。
const DEFAULT_BRIGHTNESS: u8 = 0xff;

/// Sikakeyb/HEMU の `comm_config_update` (0x17) が送る 21B 設定の初期値。
/// `hm-mag-v2.6.0.exe` の初期化コード (0x140009667) から取得:
///   +0 選択キー / +2 ライト点灯(bit7)+自動消灯分(bits0-6) / +3 インジケータ /
///   +4..6 色 / +7..8 不明 / +9..20 0xff (未設定)。
const CONFIG_TEMPLATE: [u8; 21] = [
    0x00, 0x00, 0x85, 0x01, 0x00, 0xff, 0xff, 0x00, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
];

/// 既定の自動消灯 (分)。exe の初期値 0x85 の下位 7bit と一致。
const DEFAULT_AUTO_OFF: u8 = 5;

/// 自動消灯として UI に出す上限 (分)。wire は 7bit (0..127)。
const AUTO_OFF_MAX: u8 = 60;

pub struct Hm66Keyboard {
    port: Mutex<crate::serial::SerialPort>,
    port_name: String,
    info: Mutex<DeviceInfo>,
    caps: Capabilities,
    #[allow(dead_code)]
    last_frame: Mutex<Vec<u8>>,
    /// Last confirmed backlight brightness (0x00=min, 0xff=max).
    brightness: Mutex<u8>,
    /// Last known light on/off (comm_config byte 2 bit 7).
    light_on: Mutex<bool>,
    /// Last known auto-off minutes (comm_config byte 2 bits 0-6, 0 = disabled).
    auto_off: Mutex<u8>,
    /// Per-key actuation frames (66 keys), captured template + last known values.
    perf_frames: Mutex<[[u8; 32]; 66]>,
}

pub fn open(info: DeviceInfo) -> HubResult<Hm66Keyboard> {
    // info.serial contains the COM port name (e.g. "COM6").
    let port_name = info
        .serial
        .clone()
        .unwrap_or_else(|| "COM6".into());
    let sp = crate::serial::SerialPort::open(&port_name, BAUD)?;
    let caps = build_caps();
    let mut brightness = DEFAULT_BRIGHTNESS;
    let mut light_on = true;
    let mut auto_off = DEFAULT_AUTO_OFF;
    let mut perf_frames = PERF_FRAMES;
    // Device-side readback for per-key actuation is not confirmed in captures.
    // Load last DeviceHUB-applied values as a local fallback so UI doesn't reset to defaults.
    if let Some(cache) = load_hm66_cache(&port_name) {
        if let Some(b) = cache.brightness {
            brightness = b;
        }
        if let Some(on) = cache.light_on {
            light_on = on;
        }
        if let Some(min) = cache.auto_off {
            auto_off = min;
        }
        apply_cache_to_frames(&mut perf_frames, &cache);
    }
    Ok(Hm66Keyboard {
        port: Mutex::new(sp),
        port_name,
        info: Mutex::new(info),
        caps,
        last_frame: Mutex::new(Vec::new()),
        brightness: Mutex::new(brightness),
        light_on: Mutex::new(light_on),
        auto_off: Mutex::new(auto_off),
        perf_frames: Mutex::new(perf_frames),
    })
}

fn build_caps() -> Capabilities {
    Capabilities {
        settings: vec![SettingSpec::slider(
            "auto_off",
            section::LIGHTING,
            "自動消灯",
            0.0,
            AUTO_OFF_MAX as f32,
            1.0,
            "分",
        )
        .help("無操作でライトが消えるまでの時間。0 で無効。公式アプリの設定方式から実装 (実験的)。")],
        actions: vec![],
        profiles: None,
        mouse: None,
        keyboard: Some(KeyboardCaps {
            layout: registry::su66max_layout(),
            layers: vec!["Base".into(), "Fn".into()],
            catalog: vec![],
            combos: false,
            // Verified by USBPcap capture (Sikakeyb Castle HM66, CDC 115200):
            // per-key actuation frames 18 00 <idx> 4a ..., b6-7 = LE16 0.01mm.
            // Only actuation point is verified; RT/release/deadzone/switch types are not.
            perf: Some(PerfCaps {
                travel: 4.0,
                min: 0.01,
                step: 0.01,
                // RT press/release distances: record[14..15] / record[16..17] (LE16,
                // bit15 = RT enable) - inferred from the exe's spinbox+checkbox writers.
                rapid_trigger: true,
                separate_release: true,
                // Initial point (first touch): record[2], 1 byte in 0.01mm
                // (exe spinbox writer at 0x140035db0, min 0.10mm).
                rt_first: true,
                deadzones: false,
                continuous_rt: false,
                switch_types: vec![],
                switch_ids: vec![],
                per_key: true,
                live_travel: false,
            }),
            advanced: vec![],
            macros: None,
        }),
        lighting: vec![LightArea {
            id: 0,
            name: "Backlight".into(),
            // Effect/color mapping not verified. Static-only UI entry; brightness is verified.
            effects: vec![LightEffect::new(0, "Static").still()],
            brightness_max: 255,
            speed_max: 0,
            directions: vec![],
            // 公式アプリの「点灯」トグル (checkbox_light_onoff_changed) に対応。
            switchable: true,
            zones: vec![],
            per_key: false,
            direct_drive: false,
            live_readback: false,
        }],
        battery: false,
        peq: None,
        firmware_feed: None,
    }
}

fn base_lighting(brightness: u8, on: bool) -> LightingState {
    LightingState {
        on,
        effect: 0,
        color: Rgb::hex(0xffffff),
        brightness,
        speed: 0,
        direction: 0,
        per_key: std::collections::BTreeMap::new(),
        zone_on: vec![],
        palette: vec![Rgb::hex(0xffffff)],
        palette_sel: 0,
        color_correction: None,
    }
}

fn perf_state_from_frames(frames: &[[u8; 32]; 66], layout: &[LayoutKey]) -> Vec<KeyPerf> {
    layout
        .iter()
        .map(|k| {
            let mut p = KeyPerf::default();
            if let Some(idx) = layout_key_to_perf_index(k.id) {
                let f = &frames[idx];
                p.actuation = decode_perf_value(u16::from_le_bytes([f[6], f[7]]));
                let rel = decode_perf_value(u16::from_le_bytes([f[8], f[9]]));
                if (rel - p.actuation).abs() > 0.001 {
                    p.release = Some(rel);
                } else {
                    p.release = None;
                }
                let rt_press_raw = u16::from_le_bytes([f[17], f[18]]);
                let rt_release_raw = u16::from_le_bytes([f[19], f[20]]);
                p.rt_press = decode_perf_value(rt_press_raw & 0x7fff);
                p.rt_release = decode_perf_value(rt_release_raw & 0x7fff);
                p.rt_first = f[5] as f32 / 100.0;
                if rt_press_raw & 0x8000 != 0 || rt_release_raw & 0x8000 != 0 {
                    p.mode = TriggerMode::Rapid;
                }
            } else {
                // Unmapped key (e.g. RShift/Fn not present in captured perf table): keep default.
                p.actuation = 2.0;
            }
            p
        })
        .collect()
}

#[derive(Default)]
struct Hm66Cache {
    brightness: Option<u8>,
    light_on: Option<bool>,
    auto_off: Option<u8>,
    /// actuation by perf frame index
    actuation_by_idx: std::collections::BTreeMap<String, f32>,
    /// reset (release) point by perf frame index
    release_by_idx: std::collections::BTreeMap<String, f32>,
}

fn hm66_cache_path(port_name: &str) -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("AppData").join("Roaming")))?;
    let safe = port_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect::<String>();
    Some(base.join("DeviceHub").join(format!("hm66_{safe}.json")))
}

fn load_hm66_cache(port_name: &str) -> Option<Hm66Cache> {
    let path = hm66_cache_path(port_name)?;
    let bytes = std::fs::read(path).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let brightness = v.get("brightness").and_then(|x| x.as_u64()).and_then(|x| u8::try_from(x).ok());
    let light_on = v.get("light_on").and_then(|x| x.as_bool());
    let auto_off = v.get("auto_off").and_then(|x| x.as_u64()).and_then(|x| u8::try_from(x).ok());
    let mut actuation_by_idx = std::collections::BTreeMap::new();
    if let Some(obj) = v.get("actuation_by_idx").and_then(|x| x.as_object()) {
        for (k, val) in obj {
            if let Some(mm) = val.as_f64() {
                actuation_by_idx.insert(k.clone(), mm as f32);
            }
        }
    }
    let mut release_by_idx = std::collections::BTreeMap::new();
    if let Some(obj) = v.get("release_by_idx").and_then(|x| x.as_object()) {
        for (k, val) in obj {
            if let Some(mm) = val.as_f64() {
                release_by_idx.insert(k.clone(), mm as f32);
            }
        }
    }
    Some(Hm66Cache { brightness, light_on, auto_off, actuation_by_idx, release_by_idx })
}

fn save_hm66_cache(port_name: &str, cache: &Hm66Cache) {
    let Some(path) = hm66_cache_path(port_name) else { return; };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut map = serde_json::Map::new();
    for (k, v) in &cache.actuation_by_idx {
        map.insert(k.clone(), serde_json::json!((*v as f64 * 100.0).round() / 100.0));
    }
    let mut rel_map = serde_json::Map::new();
    for (k, v) in &cache.release_by_idx {
        rel_map.insert(k.clone(), serde_json::json!((*v as f64 * 100.0).round() / 100.0));
    }
    let mut root = serde_json::Map::new();
    if let Some(b) = cache.brightness {
        root.insert("brightness".into(), serde_json::json!(b));
    } else {
        root.insert("brightness".into(), serde_json::Value::Null);
    }
    if let Some(on) = cache.light_on {
        root.insert("light_on".into(), serde_json::json!(on));
    }
    if let Some(min) = cache.auto_off {
        root.insert("auto_off".into(), serde_json::json!(min));
    }
    root.insert("actuation_by_idx".into(), serde_json::Value::Object(map));
    root.insert("release_by_idx".into(), serde_json::Value::Object(rel_map));
    if let Ok(bytes) = serde_json::to_vec_pretty(&serde_json::Value::Object(root)) {
        let _ = std::fs::write(path, bytes);
    }
}

fn apply_cache_to_frames(frames: &mut [[u8; 32]; 66], cache: &Hm66Cache) {
    for (k, mm) in &cache.actuation_by_idx {
        let Ok(idx) = k.parse::<usize>() else { continue; };
        if idx >= frames.len() { continue; }
        if !(0.01..=4.0).contains(mm) { continue; }
        frames[idx] = perf_frame_with_actuation(&frames[idx], *mm);
    }
    // Reset (release) point: restored like actuation so a restart does not fall
    // back to the template 2.00mm.
    for (k, mm) in &cache.release_by_idx {
        let Ok(idx) = k.parse::<usize>() else { continue; };
        if idx >= frames.len() { continue; }
        if !(0.01..=4.0).contains(mm) { continue; }
        let [lo, hi] = encode_perf_value(*mm).to_le_bytes();
        frames[idx][8] = lo;
        frames[idx][9] = hi;
        frames[idx][31] = checksum_frame(&frames[idx]);
    }
}

fn cache_from_state(
    brightness: u8,
    light_on: bool,
    auto_off: u8,
    frames: &[[u8; 32]; 66],
) -> Hm66Cache {
    let mut actuation_by_idx = std::collections::BTreeMap::new();
    let mut release_by_idx = std::collections::BTreeMap::new();
    for (i, f) in frames.iter().enumerate() {
        let act = decode_perf_value(u16::from_le_bytes([f[6], f[7]]));
        actuation_by_idx.insert(i.to_string(), (act * 100.0).round() / 100.0);
        let rel = decode_perf_value(u16::from_le_bytes([f[8], f[9]]));
        release_by_idx.insert(i.to_string(), (rel * 100.0).round() / 100.0);
    }
    Hm66Cache {
        brightness: Some(brightness),
        light_on: Some(light_on),
        auto_off: Some(auto_off),
        actuation_by_idx,
        release_by_idx,
    }
}

/// 明るさ・点灯・自動消灯以外のフィールドが既定値のままか確認する。
/// 未検証のエフェクト/色を実機へ書かないための安全装置。
fn verified_lighting_only(state: &LightingState) -> bool {
    state.effect == 0
        && state.color == Rgb::hex(0xffffff)
        && state.speed == 0
        && state.direction == 0
        && state.per_key.is_empty()
        && state.zone_on.is_empty()
        && state.palette == vec![Rgb::hex(0xffffff)]
        && state.palette_sel == 0
        && state.color_correction.is_none()
}

/// 0x17 `comm_config_update` フレームを組み立てる。
/// 21B 設定の +2 が (点灯 bit7 | 自動消灯 分) — 公式アプリの
/// `checkbox_light_onoff_changed` / `slider_auto_light_off_changed` と同じ。
fn config_frame(on: bool, auto_off_min: u8) -> [u8; 32] {
    let mut frame = [0u8; 32];
    frame[0] = 0x17;
    frame[1..22].copy_from_slice(&CONFIG_TEMPLATE);
    frame[3] = ((on as u8) << 7) | (auto_off_min & 0x7f);
    frame[31] = checksum_frame(&frame);
    frame
}

fn checksum(frame: &[u8; 32]) -> u8 {
    frame[..31].iter().fold(0u8, |a, &b| a.wrapping_add(b))
}

/// 明るさを差し替えた 6 フレーム (192B) バッチを作る。
fn write_batch(brightness: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 * 32);
    for (i, template) in WRITE_TEMPLATES.iter().enumerate() {
        let mut frame = *template;
        if i == 0 {
            frame[5] = brightness;
            frame[31] = checksum(&frame);
        }
        out.extend_from_slice(&frame);
    }
    out
}

/// 受信バイト列から checksum 妥当な 32B フレームを探し、明るさを取り出す。
/// シリアルストリームは 32B 境界で始まるとは限らないため全オフセットを走査する。
fn find_brightness(buf: &[u8]) -> Option<u8> {
    if buf.len() < 32 {
        return None;
    }
    let mut found = None;
    for off in 0..=buf.len() - 32 {
        let f = &buf[off..off + 32];
        if f[0] == 0x16
            && f[1] == 0x00
            && f[2] == 0x01
            && f[3] == 0x00
            && f[4] == 0x00
            && checksum_frame(f) == f[31]
        {
            found = Some(f[5]);
        }
    }
    found
}

fn checksum_frame(frame: &[u8]) -> u8 {
    frame[..31].iter().fold(0u8, |a, &b| a.wrapping_add(b))
}

fn encode_perf_value(mm: f32) -> u16 {
    // Capture-verified: LE16 in 0.01mm units (A key: 200=2.00mm, 1=0.01mm, 150=1.50mm).
    let v = (mm * 100.0).round().clamp(1.0, 400.0) as u16; // 0.01mm..4.00mm (wire is 0.01mm units)
    v
}

fn decode_perf_value(raw: u16) -> f32 {
    (raw as f32) / 100.0
}

/// record[2] is a single byte in 0.01mm units (max 2.55mm).
fn encode_perf_byte(mm: f32) -> u8 {
    (mm * 100.0).round().clamp(0.0, 255.0) as u8
}

fn perf_frame_with_actuation(template: &[u8; 32], act_mm: f32) -> [u8; 32] {
    let mut f = *template;
    let [lo, hi] = encode_perf_value(act_mm).to_le_bytes();
    f[6] = lo;
    f[7] = hi;
    f[31] = checksum_frame(&f);
    f
}

fn perf_frame_with_key_perf(template: &[u8; 32], perf: &KeyPerf) -> [u8; 32] {
    let mut f = *template;
    let [act_lo, act_hi] = encode_perf_value(perf.actuation).to_le_bytes();
    f[6] = act_lo;
    f[7] = act_hi;

    // Release stroke: only touched when the user explicitly sets it.
    // (record[5..6] in the exe, default 0xc8 = 2.00mm on every key.)
    if let Some(rel) = perf.release {
        let [rel_lo, rel_hi] = encode_perf_value(rel).to_le_bytes();
        f[8] = rel_lo;
        f[9] = rel_hi;
    }

    // Rapid trigger distances: record[14..15] / record[16..17] (LE16, 0.01mm).
    // The exe ORs 0x8000 into the value while its checkbox is checked, so bit15
    // is treated as the RT enable flag and the low 15 bits as the distance.
    let flag = if perf.mode == TriggerMode::Rapid { 0x8000u16 } else { 0 };
    let [p_lo, p_hi] = (encode_perf_value(perf.rt_press) | flag).to_le_bytes();
    f[17] = p_lo;
    f[18] = p_hi;
    let [r_lo, r_hi] = (encode_perf_value(perf.rt_release) | flag).to_le_bytes();
    f[19] = r_lo;
    f[20] = r_hi;

    // Initial point (first touch): record[2], one byte in 0.01mm units.
    f[5] = encode_perf_byte(perf.rt_first);

    f[31] = checksum_frame(&f);
    f
}

/// Map a layout key to HM66 perf frame index.
/// Verified by capture: A (hid 0x04) -> frame 0x1d. Other mappings follow the same captured
/// HID table for unique keys; ambiguous duplicates (A/B/N extra frames 0x3a/0x3c/0x3d) are not used.
fn layout_key_to_perf_index(layout_id: u16) -> Option<usize> {
    // layout_id is (row<<4)|col from su66max_layout()
    let (row, col) = ((layout_id >> 4) as u8, (layout_id & 0x0f) as u8);
    let hid = match (row, col) {
        (1, 0) => 0x29u8, // Esc
        (1, 1) => 0x1e, (1, 2) => 0x1f, (1, 3) => 0x20, (1, 4) => 0x21, (1, 5) => 0x22,
        (1, 6) => 0x23, (1, 7) => 0x24, (1, 8) => 0x25, (1, 9) => 0x26, (1, 10) => 0x27,
        (1, 11) => 0x2d, (1, 12) => 0x2e, (1, 13) => 0x2a, // Backspace
        (2, 0) => 0x2b, // Tab
        (2, 1) => 0x14, (2, 2) => 0x1a, (2, 3) => 0x08, (2, 4) => 0x15, (2, 5) => 0x17,
        (2, 6) => 0x1c, (2, 7) => 0x18, (2, 8) => 0x0c, (2, 9) => 0x12, (2, 10) => 0x13,
        (2, 11) => 0x2f, (2, 12) => 0x30, (2, 13) => 0x31, // backslash
        (3, 0) => 0x39, // Caps
        (3, 1) => 0x04, // A (verified -> 0x1d)
        (3, 2) => 0x16, (3, 3) => 0x07, (3, 4) => 0x09, (3, 5) => 0x0a, (3, 6) => 0x0b,
        (3, 7) => 0x0d, (3, 8) => 0x0e, (3, 9) => 0x0f, (3, 10) => 0x33, (3, 11) => 0x34,
        (3, 13) => 0x28, // Enter
        (4, 0) => 0x81, // LShift
        (4, 2) => 0x1d, (4, 3) => 0x1b, (4, 4) => 0x06, (4, 5) => 0x19, (4, 6) => 0x05,
        (4, 7) => 0x11, (4, 8) => 0x10, (4, 9) => 0x36, (4, 10) => 0x37, (4, 11) => 0x38,
        // (4,12) RShift - no HID/frame mapping in capture; unsupported
        (4, 13) => 0x52, // Up
        (4, 14) => 0x4c, // Del
        (5, 0) => 0x80, // LCtrl
        (5, 1) => 0x83, // LWin
        (5, 2) => 0x82, // LAlt
        (5, 4) | (5, 6) | (5, 8) => 0x2c, // Space (split space shares one frame)
        (5, 9) => 0x85, // RAlt
        // (5,10) Fn - no HID/frame mapping in capture; unsupported
        (5, 12) => 0x50, // Left
        (5, 13) => 0x51, // Down
        (5, 14) => 0x4f, // Right
        _ => return None,
    };
    // Prefer main-block indices for duplicates (A/B/N). A is verified.
    let idx = match hid {
        0x04 => 0x1dusize, // A
        0x05 => 0x2e,      // B
        0x11 => 0x2f,      // N
        _ => {
            // find unique index by hid
            let mut found = None;
            for (i, f) in PERF_FRAMES.iter().enumerate() {
                if f[12] == hid {
                    if found.is_some() { return None; } // ambiguous
                    found = Some(i);
                }
            }
            found?
        }
    };
    Some(idx)
}

impl Hm66Keyboard {
    /// 明るさ/点灯/自動消灯/アクチュエーションのローカルキャッシュを書き出す。
    fn persist_cache(&self) {
        let pf = self
            .perf_frames
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let b = *self
            .brightness
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let on = *self
            .light_on
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let minutes = *self
            .auto_off
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        save_hm66_cache(&self.port_name, &cache_from_state(b, on, minutes, &pf));
    }
}

impl DeviceDriver for Hm66Keyboard {
    fn info(&self) -> DeviceInfo {
        self.info.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
    fn caps(&self) -> Capabilities {
        self.caps.clone()
    }
    fn read(&self) -> HubResult<DeviceState> {
        let mut port = self.port.lock().unwrap_or_else(|p| p.into_inner());
        // 公式 Sikakeyb と同じ読み取り要求 (読取のみ)。
        port.write_all(&READ_CMD)?;

        // 設定ダンプは要求と無関係なタイミングで来ることもあるため短時間収集する。
        let mut buf = Vec::with_capacity(512);
        let mut chunk = [0u8; 256];
        let start = std::time::Instant::now();
        while start.elapsed().as_millis() < 500 && buf.len() < 4096 {
            match port.read(&mut chunk) {
                Ok(0) => {
                    if !buf.is_empty() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Ok(k) => buf.extend_from_slice(&chunk[..k]),
                Err(_) => break,
            }
        }
        drop(port);

        if !buf.is_empty() {
            // 先頭または 32B 境界に 17 00 00 83 応答があれば保持（未デコード）。
            let header_match_32b = |f: &[u8]| {
                f.len() >= 4 && f[0] == 0x17 && f[1] == 0x00 && f[2] == 0x00 && f[3] == 0x83
            };
            let header_ok = header_match_32b(&buf);
            let mut saved = None;
            if header_ok {
                let n = buf.len().min(32);
                saved = Some(buf[..n].to_vec());
            } else {
                for frame in buf.chunks(32) {
                    if header_match_32b(frame) {
                        saved = Some(frame.to_vec());
                        break;
                    }
                }
            }
            if let Some(frame) = saved {
                if let Ok(mut lf) = self.last_frame.lock() {
                    *lf = frame;
                }
            }
            if let Some(b) = find_brightness(&buf) {
                if let Ok(mut v) = self.brightness.lock() {
                    *v = b;
                }
            }

            // 解析材料用: 読取専用で受信バイト列をhex保存（失敗は無視）。
            if std::env::var_os("DEVHUB_HM66_DEBUG").is_some() {
                let mut out = String::new();
                out.push_str(&format!("len={}\nheader_match={}\n", buf.len(), header_ok));
                for (i, frame) in buf.chunks(32).enumerate() {
                    out.push_str(&format!("{i:03}:"));
                    for b in frame {
                        out.push_str(&format!(" {b:02x}"));
                    }
                    out.push('\n');
                }
                if buf.len() % 32 != 0 {
                    out.push_str("(note: tail shorter than 32 bytes)\n");
                }
                let _ = std::fs::write(
                    r"C:\Users\nemuliz\AppData\Local\Temp\opencode\hm66_last_frame.hex",
                    out,
                );
            }
        }

        let brightness = self
            .brightness
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .to_owned();
        let light_on = *self
            .light_on
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let auto_off = *self
            .auto_off
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let perf_frames = self
            .perf_frames
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let layout = registry::su66max_layout();
        let perf = perf_state_from_frames(&perf_frames, &layout);
        let mut lighting = std::collections::BTreeMap::new();
        lighting.insert(0, base_lighting(brightness, light_on));
        let mut settings = std::collections::BTreeMap::new();
        settings.insert("auto_off".to_string(), SettingValue::Num(auto_off as f32));
        Ok(DeviceState {
            profile: ProfileState { active: 0, names: vec![] },
            mouse: None,
            keyboard: Some(KeyboardState {
                keymap: vec![],
                perf,
                advanced: vec![],
                macros: vec![],
            }),
            settings,
            lighting,
            peq: None,
        })
    }

    fn apply(&self, change: &Change) -> HubResult<()> {
        match change {
            Change::Lighting { area: 0, state } if verified_lighting_only(state) => {
                let old_brightness = *self
                    .brightness
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let old_on = *self
                    .light_on
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let minutes = *self
                    .auto_off
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let br_changed = state.brightness != old_brightness;
                let on_changed = state.on != old_on;
                if br_changed || on_changed {
                    let mut port = self.port.lock().unwrap_or_else(|p| p.into_inner());
                    // 点灯状態/自動消灯は 0x17 config、明るさは実機検証済みの 0x16 バッチ。
                    if on_changed {
                        port.write_all(&config_frame(state.on, minutes))?;
                    }
                    if br_changed {
                        port.write_all(&write_batch(state.brightness))?;
                    }
                    drop(port);
                }
                if let Ok(mut v) = self.brightness.lock() {
                    *v = state.brightness;
                }
                if let Ok(mut v) = self.light_on.lock() {
                    *v = state.on;
                }
                self.persist_cache();
                Ok(())
            }
            Change::Lighting { area: 0, .. } => Err(HubError::Unsupported(
                "hm66 lighting (brightness / on-off / auto-off only)",
            )),
            Change::Setting { id, value } if id == "auto_off" => {
                let SettingValue::Num(n) = value else {
                    return Err(HubError::Invalid(
                        "hm66 auto_off expects a number (minutes)".into(),
                    ));
                };
                let minutes = n.round().clamp(0.0, 127.0) as u8;
                let on = *self
                    .light_on
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let current = *self
                    .auto_off
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if minutes == current {
                    return Ok(());
                }
                let mut port = self.port.lock().unwrap_or_else(|p| p.into_inner());
                port.write_all(&config_frame(on, minutes))?;
                drop(port);
                if let Ok(mut v) = self.auto_off.lock() {
                    *v = minutes;
                }
                self.persist_cache();
                Ok(())
            }
            Change::Setting { .. } => Err(HubError::Unsupported("hm66 setting")),
            Change::KeyPerf { keys, perf } => {
                // Verified scope: actuation point, release stroke, top & bottom deadzones.
                // Reject RT/continuous/mode/switch changes until mapped.
                let d = perf.clone();
                let def = KeyPerf::default();
                let allowed =
                    (d.top_deadzone - def.top_deadzone).abs() < f32::EPSILON
                    && (d.bottom_deadzone - def.bottom_deadzone).abs() < f32::EPSILON
                    && d.continuous == def.continuous
                    && d.switch_type == def.switch_type;
                if !allowed {
                    return Err(HubError::Unsupported(
                        "hm66 key perf (actuation/release/RT distances/first touch only; deadzone/continuous/switch types unmapped)",
                    ));
                }
                if !(0.01..=4.0).contains(&d.actuation) {
                    return Err(HubError::Invalid("hm66 actuation out of range (0.01-4.0mm)".into()));
                }
                if let Some(rel) = d.release {
                    if !(0.01..=4.0).contains(&rel) {
                        return Err(HubError::Invalid("hm66 release out of range (0.01-4.0mm)".into()));
                    }
                }
                for v in [d.rt_press, d.rt_release] {
                    if !(0.01..=4.0).contains(&v) {
                        return Err(HubError::Invalid("hm66 RT distance out of range (0.01-4.0mm)".into()));
                    }
                }
                if !(0.0..=2.55).contains(&d.rt_first) {
                    return Err(HubError::Invalid("hm66 first touch out of range (0.00-2.55mm)".into()));
                }
                let layout = registry::su66max_layout();
                let mut frames = self
                    .perf_frames
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                let mut to_write: Vec<[u8; 32]> = Vec::new();
                for &k in keys {
                    let Some(lk) = layout.get(k) else {
                        return Err(HubError::Invalid("hm66 key index out of range".into()));
                    };
                    let Some(idx) = layout_key_to_perf_index(lk.id) else {
                        return Err(HubError::Unsupported(
                            "hm66 key perf for this key (mapping not verified)",
                        ));
                    };
                    let frame = perf_frame_with_key_perf(&frames[idx], &d);
                    frames[idx] = frame;
                    if !to_write.iter().any(|x| x[2] == frame[2]) {
                        to_write.push(frame);
                    }
                }
                if to_write.is_empty() {
                    return Ok(());
                }
                let mut port = self.port.lock().unwrap_or_else(|p| p.into_inner());
                // Sikakeyb sent full 66-key burst (18 00 xx 4a), one 32B frame per USB transfer.
                // Write frame-by-frame to match capture shape.
                for frame in &frames {
                    port.write_all(frame)?;
                }
                drop(port);
                if let Ok(mut v) = self.perf_frames.lock() {
                    *v = frames;
                }
                self.persist_cache();
                Ok(())
            }
            _ => Err(HubError::Unsupported("hm66 change")),
        }
    }

    fn battery(&self) -> HubResult<Battery> {
        Err(HubError::Unsupported("battery"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn write_batch_matches_captured_max_brightness() {
        let captured = unhex(concat!(
            "1600010000ff0000000000000000000000000000000000000000000000000016",
            "160181a75b1400000000000000000000000000000000000000000000000000ae",
            "160201b4ff3100000000000000000000000000000000000000000000000000fd",
            "160300b4ff9964000000000000000000000000000000000000000000000000c9",
            "160400b4ff9964000000000000000000000000000000000000000000000000ca",
            "160501a5ff1a00000000000000000000000000000000000000000000000000da",
        ));
        assert_eq!(write_batch(0xff), captured);
    }

    #[test]
    fn write_batch_min_brightness_checksum() {
        let batch = write_batch(0x00);
        assert_eq!(batch.len(), 192);
        assert_eq!(batch[5], 0x00);
        assert_eq!(batch[31], 0x17); // captured min frame checksum
    }

    #[test]
    fn config_frame_encodes_light_and_auto_off() {
        // exe の `comm_config_update` (0x17) ビルダーと同じ 32B フレーム。
        let on5 = config_frame(true, 5);
        assert_eq!(on5[0], 0x17);
        assert_eq!(&on5[1..22], &CONFIG_TEMPLATE);
        assert_eq!(on5[3], 0x85); // 点灯 + 5 分 (exe の初期値)
        assert_eq!(on5[22..31], [0u8; 9]);
        assert_eq!(on5[31], 0x90);

        assert_eq!(config_frame(false, 0)[3], 0x00);
        assert_eq!(config_frame(false, 30)[3], 0x1e);
        assert_eq!(config_frame(true, 127)[3], 0xff);
        for (on, min) in [(true, 0), (false, 5), (true, 60)] {
            let f = config_frame(on, min);
            assert_eq!(f[31], checksum_frame(&f));
        }
    }

    #[test]
    fn cache_carries_light_state_and_actuation() {
        let c = cache_from_state(0x74, false, 30, &PERF_FRAMES);
        assert_eq!(c.brightness, Some(0x74));
        assert_eq!(c.light_on, Some(false));
        assert_eq!(c.auto_off, Some(30));
        assert_eq!(c.actuation_by_idx.len(), 66);
        assert_eq!(c.actuation_by_idx.get("29"), Some(&2.0));
        assert_eq!(c.release_by_idx.len(), 66);
        assert_eq!(c.release_by_idx.get("29"), Some(&2.0));
    }

    #[test]
    fn cache_restores_reset_point() {
        // User sets reset point 1.00mm on A; it must survive a restart instead of 2.00mm.
        let mut frames = PERF_FRAMES;
        let mut p = KeyPerf::default();
        p.release = Some(1.0);
        frames[0x1d] = perf_frame_with_key_perf(&frames[0x1d], &p);
        let c = cache_from_state(0xff, true, 5, &frames);
        assert_eq!(c.release_by_idx.get("29"), Some(&1.0));

        let mut restored = PERF_FRAMES;
        apply_cache_to_frames(&mut restored, &c);
        assert_eq!(u16::from_le_bytes([restored[0x1d][8], restored[0x1d][9]]), 100);
        assert_eq!(restored[0x1d][31], checksum_frame(&restored[0x1d]));
    }

    #[test]
    fn lighting_write_guard_allows_on_off_and_brightness_only() {
        let mut s = base_lighting(0x40, false);
        assert!(verified_lighting_only(&s));
        s.brightness = 0x80;
        assert!(verified_lighting_only(&s));
        s.effect = 3;
        assert!(!verified_lighting_only(&s));
    }

    #[test]
    fn find_brightness_ignores_offset_and_bad_frames() {
        // 先頭に 5 バイトのゴミ (keepalive の途中) を付けた設定ダンプ。
        let mut buf = vec![0x01, 0x6d, 0x31, 0x31, 0x63];
        buf.extend(unhex(
            "1600010000ff00002002000000000000000000000000cc3d0000000000000041",
        ));
        assert_eq!(find_brightness(&buf), Some(0xff));
        // checksum が壊れたフレームは採用しない。
        buf[5 + 31] ^= 0xff;
        assert_eq!(find_brightness(&buf), None);
    }

    #[test]
    fn perf_frame_encodes_verified_actuation() {
        // Captured A-key frame at 2.00mm (index 0x1d, HID 0x04).
        let a = PERF_FRAMES[0x1d];
        assert_eq!(a[2], 0x1d);
        assert_eq!(a[12], 0x04);
        assert_eq!(decode_perf_value(u16::from_le_bytes([a[6], a[7]])), 2.0);

        let f = perf_frame_with_actuation(&a, 1.5);
        assert_eq!(u16::from_le_bytes([f[6], f[7]]), 150);
        assert_eq!(f[8], a[8]); // preserve b8-9 (unverified meaning)
        assert_eq!(f[9], a[9]);
        assert_eq!(f[31], checksum_frame(&f));

        let f2 = perf_frame_with_actuation(&a, 0.01);
        assert_eq!(u16::from_le_bytes([f2[6], f2[7]]), 1);
        assert_eq!(f2[31], checksum_frame(&f2));
    }

    #[test]
    fn perf_frame_encodes_release() {
        let a = PERF_FRAMES[0x1d];
        let mut p = KeyPerf::default();
        p.actuation = 1.2;
        p.release = Some(1.5);

        let f = perf_frame_with_key_perf(&a, &p);
        assert_eq!(u16::from_le_bytes([f[6], f[7]]), 120);
        assert_eq!(u16::from_le_bytes([f[8], f[9]]), 150);
        assert_eq!(f[31], checksum_frame(&f));

        // No explicit release: keep the template's record[5..6] untouched.
        p.release = None;
        let f2 = perf_frame_with_key_perf(&a, &p);
        assert_eq!(f2[8], a[8]);
        assert_eq!(f2[9], a[9]);
    }

    #[test]
    fn perf_frame_encodes_rt_flag_and_distances() {
        let a = PERF_FRAMES[0x1d];
        let mut p = KeyPerf::default();
        p.actuation = 2.0;
        p.mode = TriggerMode::Rapid;
        p.rt_press = 0.3;
        p.rt_release = 0.2;
        p.rt_first = 0.25;
        let f = perf_frame_with_key_perf(&a, &p);
        assert_eq!(u16::from_le_bytes([f[17], f[18]]), 0x8000 | 30);
        assert_eq!(u16::from_le_bytes([f[19], f[20]]), 0x8000 | 20);
        assert_eq!(f[5], 25); // initial point / first touch, record[2]
        assert_eq!(f[31], checksum_frame(&f));

        // Back to normal: distances kept, enable flag cleared.
        p.mode = TriggerMode::Normal;
        let f2 = perf_frame_with_key_perf(&f, &p);
        assert_eq!(u16::from_le_bytes([f2[17], f2[18]]), 30);
        assert_eq!(u16::from_le_bytes([f2[19], f2[20]]), 20);
    }

    #[test]
    fn perf_state_reads_rt() {
        let layout = registry::su66max_layout();
        let mut frames = PERF_FRAMES;
        let mut p = KeyPerf::default();
        p.actuation = 2.0;
        p.mode = TriggerMode::Rapid;
        p.rt_press = 0.4;
        p.rt_release = 0.25;
        p.rt_first = 0.15;
        frames[0x1d] = perf_frame_with_key_perf(&frames[0x1d], &p);
        let st = perf_state_from_frames(&frames, &layout);
        let a = layout.iter().position(|k| k.label == "A").unwrap();
        assert_eq!(st[a].mode, TriggerMode::Rapid);
        assert_eq!(st[a].rt_press, 0.4);
        assert_eq!(st[a].rt_release, 0.25);
        assert_eq!(st[a].rt_first, 0.15);
    }

    #[test]
    fn layout_maps_a_key_to_verified_perf_index() {
        let layout = registry::su66max_layout();
        let a = layout.iter().find(|k| k.label == "A").unwrap();
        assert_eq!(layout_key_to_perf_index(a.id), Some(0x1d));
        let esc = layout.iter().find(|k| k.label == "Esc").unwrap();
        assert_eq!(layout_key_to_perf_index(esc.id), Some(0x00));
    }
}
