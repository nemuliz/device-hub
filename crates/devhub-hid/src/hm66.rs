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
use std::sync::Mutex;

/// 実機キャプチャで確認した設定読み取り要求 (checksum 込み)。
pub(crate) const READ_CMD: [u8; 32] = [
    0x17, 0x00, 0x00, 0x83, 0x00, 0x00, 0x00, 0x00, 0x20, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0xbc,
];

/// Sikakeyb が明るさ変更時に送出した 6 フレームバッチ。
/// frame 0 の 5 バイト目だけが明るさ (0x00..0xff)。それ以外は fixed。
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

pub struct Hm66Keyboard {
    port: Mutex<crate::serial::SerialPort>,
    info: Mutex<DeviceInfo>,
    caps: Capabilities,
    #[allow(dead_code)]
    last_frame: Mutex<Vec<u8>>,
    /// 最後に確認/書き込みした明るさ (0x00 = 最小, 0xff = 最大)。
    brightness: Mutex<u8>,
}

pub fn open(info: DeviceInfo) -> HubResult<Hm66Keyboard> {
    // info.serial から COM ポート名を取る
    let port_name = info
        .serial
        .clone()
        .unwrap_or_else(|| "COM6".into());
    let sp = crate::serial::SerialPort::open(&port_name, BAUD)?;
    let caps = build_caps();
    Ok(Hm66Keyboard {
        port: Mutex::new(sp),
        info: Mutex::new(info),
        caps,
        last_frame: Mutex::new(Vec::new()),
        brightness: Mutex::new(DEFAULT_BRIGHTNESS),
    })
}

fn build_caps() -> Capabilities {
    Capabilities {
        settings: vec![],
        actions: vec![],
        profiles: None,
        mouse: None,
        keyboard: Some(KeyboardCaps {
            layout: registry::su66max_layout(),
            layers: vec!["Base".into(), "Fn".into()],
            catalog: vec![],
            combos: false,
            perf: None,
            advanced: vec![],
            macros: None,
        }),
        lighting: vec![LightArea {
            id: 0,
            name: "Backlight".into(),
            // エフェクト/色は未検証。UI を動かすための単一エントリのみ。
            effects: vec![LightEffect::new(0, "Static").still()],
            brightness_max: 255,
            speed_max: 0,
            directions: vec![],
            switchable: false,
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

fn base_lighting(brightness: u8) -> LightingState {
    LightingState {
        on: true,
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

/// 明るさ以外のフィールドが既定値のままか確認する。
/// 未検証のエフェクト/色を実機へ書かないための安全装置。
fn only_brightness_changed(state: &LightingState) -> bool {
    state.on
        && state.effect == 0
        && state.color == Rgb::hex(0xffffff)
        && state.speed == 0
        && state.direction == 0
        && state.per_key.is_empty()
        && state.zone_on.is_empty()
        && state.palette == vec![Rgb::hex(0xffffff)]
        && state.palette_sel == 0
        && state.color_correction.is_none()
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
        let mut lighting = std::collections::BTreeMap::new();
        lighting.insert(0, base_lighting(brightness));
        Ok(DeviceState {
            profile: ProfileState { active: 0, names: vec![] },
            mouse: None,
            keyboard: Some(KeyboardState {
                keymap: vec![],
                perf: vec![],
                advanced: vec![],
                macros: vec![],
            }),
            settings: std::collections::BTreeMap::new(),
            lighting,
            peq: None,
        })
    }

    fn apply(&self, change: &Change) -> HubResult<()> {
        match change {
            Change::Lighting { area: 0, state } if only_brightness_changed(state) => {
                let batch = write_batch(state.brightness);
                let mut port = self.port.lock().unwrap_or_else(|p| p.into_inner());
                port.write_all(&batch)?;
                drop(port);
                if let Ok(mut v) = self.brightness.lock() {
                    *v = state.brightness;
                }
                Ok(())
            }
            Change::Lighting { area: 0, .. } => Err(HubError::Unsupported(
                "hm66 lighting (brightness only)",
            )),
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
}
