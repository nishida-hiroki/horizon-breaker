//! README の見本画像を作るための撮影（普段は何もしない）。
//!
//! - `HB_SHOT=<file.ppm>`: `HB_SHOT_AFTER` 秒（既定 4）後の画面を 1 枚保存して終了
//! - `HB_REC=<dir>`: 時刻を 1/`HB_REC_FPS`（既定 20）秒ずつ進めながら、
//!   `HB_REC_FROM`〜`HB_REC_TO` 秒の画面を `<dir>/00000.ppm` から順に保存して終了
//!
//! 録画中は実際の時刻ではなく、コマ番号から決めた時刻を使う（コマ落ちしても動きが等間隔になる）。

use egui::{Context, Event, Id, UserData, ViewportCommand};

fn env_f64(key: &str, default: f64) -> f64 {
    std::env::var(key).ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

/// 今の時刻。録画中はコマ番号から決める
pub fn time(ctx: &Context) -> f64 {
    if std::env::var("HB_REC").is_err() {
        return ctx.input(|i| i.time);
    }
    let frame = ctx.data_mut(|d| {
        let f = d.get_temp_mut_or(Id::new("rec_frame"), 0u64);
        *f += 1;
        *f
    });
    frame as f64 / env_f64("HB_REC_FPS", 20.0)
}

/// 録画中は 1 コマぶんの経過時間を固定する
pub fn frame_dt() -> Option<f32> {
    std::env::var("HB_REC").ok().map(|_| 1.0 / env_f64("HB_REC_FPS", 20.0) as f32)
}

/// 毎フレームの最後に呼ぶ
pub fn after_frame(ctx: &Context, t: f64) {
    if let Ok(dir) = std::env::var("HB_REC") {
        record(ctx, t, &dir);
    } else if let Ok(path) = std::env::var("HB_SHOT") {
        shot(ctx, t, &path);
    }
}

fn shot(ctx: &Context, t: f64, path: &str) {
    let id = Id::new("shot");
    if t > env_f64("HB_SHOT_AFTER", 4.0) && !ctx.data_mut(|d| *d.get_temp_mut_or(id, false)) {
        ctx.data_mut(|d| d.insert_temp(id, true));
        ctx.send_viewport_cmd(ViewportCommand::Screenshot(UserData::default()));
    }
    for (img, _) in screenshots(ctx) {
        save(&img, path);
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
}

fn record(ctx: &Context, t: f64, dir: &str) {
    let (from, to, fps) = (env_f64("HB_REC_FROM", 0.0), env_f64("HB_REC_TO", 4.0), env_f64("HB_REC_FPS", 20.0));
    if t >= from && t <= to {
        // どのコマの画面かを添えて撮る
        let n = ((t - from) * fps).round() as u64;
        ctx.send_viewport_cmd(ViewportCommand::Screenshot(UserData::new(n)));
    }
    for (img, n) in screenshots(ctx) {
        if let Some(n) = n {
            let _ = std::fs::create_dir_all(dir);
            save(&img, &format!("{dir}/{n:05}.ppm"));
        }
    }
    // 撮り終えて、少し待ってから閉じる（最後のコマが届くのを待つ）
    if t > to + 0.5 {
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
}

fn screenshots(ctx: &Context) -> Vec<(std::sync::Arc<egui::ColorImage>, Option<u64>)> {
    ctx.input(|i| {
        i.events
            .iter()
            .filter_map(|e| match e {
                Event::Screenshot { image, user_data, .. } => {
                    Some((image.clone(), user_data.data.as_ref().and_then(|d| d.downcast_ref::<u64>().copied())))
                }
                _ => None,
            })
            .collect()
    })
}

fn save(img: &egui::ColorImage, path: &str) {
    let mut out = format!("P6\n{} {}\n255\n", img.size[0], img.size[1]).into_bytes();
    for p in &img.pixels {
        out.extend_from_slice(&[p.r(), p.g(), p.b()]);
    }
    let _ = std::fs::write(path, out);
}
