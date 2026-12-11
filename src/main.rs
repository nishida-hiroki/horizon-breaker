// Windows で起動したときに黒いコンソール窓を出さない
#![cfg_attr(windows, windows_subsystem = "windows")]
//! HORIZON BREAKER: sf-hud を使った 3D 空間戦闘。
//!
//! 3 次元の宇宙を自由に飛び、まわりから迫る敵機を撃ち落とす。撃墜した敵はブラックホールに吸い込まれてから爆発する。
//!
//! 操作: W/S（↑/↓）機首の上げ下げ、A/D（←/→）旋回、Q/E 傾け、Shift 加速、Space 射撃、Enter 開始
//!
//! VERSUS: 相手のホスト名を入れて mDNS で引き、1 対 1 で戦う（先に 5 機落とした方の勝ち）。

mod net;

use std::f32::consts::{PI, TAU};
use std::net::SocketAddr;

use net::Msg;

use egui::{Align2, Color32, Context, FontId, Key, Pos2, Rect, RichText, Stroke, vec2};
use sf_hud::space::{self, BlackHole, EXPLOSION_SECS, Projection, V3};
use sf_hud::{self as hud, AMBER, CYAN, CYAN_DIM, GREEN, MAGENTA, TEXT, TEXT_DIM, fx};

fn main() -> eframe::Result {
    eframe::run_native(
        "HORIZON BREAKER",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1280.0, 800.0])
                .with_min_inner_size([960.0, 600.0])
                .with_title("HORIZON BREAKER"),
            ..Default::default()
        },
        Box::new(|cc| {
            hud::apply_theme(&cc.egui_ctx);
            Ok(Box::new(Game::new()))
        }),
    )
}

// ---- ベクトル ------------------------------------------------------------------

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn mul(a: V3, k: f32) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn len(a: V3) -> f32 {
    dot(a, a).sqrt()
}
fn norm(a: V3) -> V3 {
    let l = len(a).max(1e-6);
    mul(a, 1.0 / l)
}
fn lerp3(a: V3, b: V3, k: f32) -> V3 {
    add(a, mul(sub(b, a), k))
}
/// v を軸 axis（単位ベクトル）まわりに angle 回す
fn rotate(v: V3, axis: V3, angle: f32) -> V3 {
    let (s, c) = angle.sin_cos();
    add(add(mul(v, c), mul(cross(axis, v), s)), mul(axis, dot(axis, v) * (1.0 - c)))
}

fn ease(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    1.0 - (1.0 - x).powi(3)
}

/// 決まった値を返す疑似乱数（0..1）
fn hash(i: u32) -> f32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFF) as f32 / 65535.0
}

struct Rng(u32);
impl Rng {
    fn f(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as f32 / (1u32 << 24) as f32
    }
    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.f()
    }
    fn dir(&mut self) -> V3 {
        let y = self.range(-1.0, 1.0);
        let a = self.range(0.0, TAU);
        let r = (1.0 - y * y).sqrt();
        [r * a.cos(), y, r * a.sin()]
    }
}

/// 向き（右、上、前）。前が機首
#[derive(Clone, Copy)]
struct Basis {
    r: V3,
    u: V3,
    f: V3,
}

impl Basis {
    const IDENTITY: Basis = Basis { r: [1.0, 0.0, 0.0], u: [0.0, 1.0, 0.0], f: [0.0, 0.0, -1.0] };

    fn fix(mut self) -> Self {
        self.f = norm(self.f);
        self.r = norm(cross(self.f, self.u));
        self.u = cross(self.r, self.f);
        self
    }

    fn turn(self, pitch: f32, yaw: f32, roll: f32) -> Self {
        let mut b = self;
        b.f = rotate(b.f, b.r, pitch);
        b.u = rotate(b.u, b.r, pitch);
        b.f = rotate(b.f, b.u, -yaw);
        b.r = rotate(b.r, b.u, -yaw);
        b.u = rotate(b.u, b.f, roll);
        b.r = rotate(b.r, b.f, roll);
        b.fix()
    }

    /// 前を target の方向へ、最大 max だけ向ける
    fn steer(self, target: V3, max: f32) -> Self {
        let want = norm(target);
        let axis = cross(self.f, want);
        let s = len(axis);
        if s < 1e-5 {
            return self;
        }
        let ang = s.asin().min(max);
        let ang = if dot(self.f, want) < 0.0 { max } else { ang };
        let axis = mul(axis, 1.0 / s);
        Basis { r: rotate(self.r, axis, ang), u: rotate(self.u, axis, ang), f: rotate(self.f, axis, ang) }.fix()
    }

    /// 機体の座標（x 右、y 上、z 機首）を世界へ
    fn apply(&self, q: V3) -> V3 {
        add(add(mul(self.r, q[0]), mul(self.u, q[1])), mul(self.f, q[2]))
    }
}

// ---- 形 ------------------------------------------------------------------------

type Edges = Vec<(V3, V3)>;

fn ring(pts: &[V3], e: &mut Edges) {
    for i in 0..pts.len() {
        e.push((pts[i], pts[(i + 1) % pts.len()]));
    }
}

fn circle(n: usize, f: impl Fn(f32) -> V3) -> Vec<V3> {
    (0..n).map(|i| f(i as f32 / n as f32 * TAU)).collect()
}

/// 矢じり形の機体（機首 +z）
fn ship() -> Edges {
    let mut e = Vec::new();
    let nose = [0.0, 0.0, 1.0];
    let mid = [[-0.28, 0.16, 0.1], [0.28, 0.16, 0.1], [0.3, -0.12, 0.1], [-0.3, -0.12, 0.1]];
    let tail = [[-0.36, 0.2, -0.7], [0.36, 0.2, -0.7], [0.36, -0.14, -0.7], [-0.36, -0.14, -0.7]];
    ring(&mid, &mut e);
    ring(&tail, &mut e);
    for i in 0..4 {
        e.push((nose, mid[i]));
        e.push((mid[i], tail[i]));
    }
    for s in [-1.0_f32, 1.0] {
        ring(&[[0.3 * s, -0.02, 0.0], [1.15 * s, -0.08, -0.75], [0.36 * s, -0.02, -0.6]], &mut e);
        ring(&[[0.3 * s, 0.2, -0.35], [0.3 * s, 0.55, -0.78], [0.3 * s, 0.2, -0.7]], &mut e);
    }
    for x in [-0.17_f32, 0.17] {
        ring(&circle(10, |a| [x + 0.11 * a.cos(), 0.03 + 0.11 * a.sin(), -0.74]), &mut e);
    }
    e
}

/// 球の偵察機
fn orb() -> Edges {
    let r = 0.6;
    let mut e = Vec::new();
    for lat in [-45.0_f32, 0.0, 45.0] {
        let (y, rr) = (r * lat.to_radians().sin(), r * lat.to_radians().cos());
        ring(&circle(18, |a| [rr * a.cos(), y, rr * a.sin()]), &mut e);
    }
    for k in 0..4 {
        let lon = k as f32 / 4.0 * PI;
        ring(&circle(18, |a| [r * a.cos() * lon.cos(), r * a.sin(), r * a.cos() * lon.sin()]), &mut e);
    }
    // 前に突き出た砲身
    e.push(([0.0, 0.0, r], [0.0, 0.0, r + 0.5]));
    e
}

/// 箱形の輸送艦（硬い）
fn hauler() -> Edges {
    let (w, h, d) = (0.9, 0.6, 1.3);
    let c = |x: f32, y: f32, z: f32| [x * w, y * h, z * d];
    let mut e = Vec::new();
    for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        e.push((c(x, y, -1.0), c(x, y, 1.0)));
    }
    for z in [-1.0, -0.3, 0.4, 1.0] {
        ring(&[c(-1.0, -1.0, z), c(1.0, -1.0, z), c(1.0, 1.0, z), c(-1.0, 1.0, z)], &mut e);
    }
    ring(&[c(-0.5, 1.0, 0.6), c(0.5, 1.0, 0.6), c(0.5, 1.5, 0.3), c(-0.5, 1.5, 0.3)], &mut e);
    e
}

/// ごつごつした岩
fn rock(seed: u32) -> Edges {
    let mut pts = Vec::new();
    for i in 0..14u32 {
        let y = 1.0 - 2.0 * (i as f32 + 0.5) / 14.0;
        let r = (1.0 - y * y).sqrt();
        let a = i as f32 * 2.4;
        let k = 0.7 + 0.5 * hash(seed * 31 + i);
        pts.push([r * a.cos() * k, y * k, r * a.sin() * k]);
    }
    let mut e = Vec::new();
    for i in 0..pts.len() {
        // 近い 3 点とつなぐ
        let mut near: Vec<(f32, usize)> = (0..pts.len()).filter(|j| *j != i).map(|j| (len(sub(pts[i], pts[j])), j)).collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, j) in near.iter().take(3) {
            if i < *j {
                e.push((pts[i], pts[*j]));
            }
        }
    }
    e
}

// ---- 世界 ----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Fighter,
    Scout,
    Hauler,
}

impl Kind {
    fn radius(self) -> f32 {
        match self {
            Kind::Fighter => 1.0,
            Kind::Scout => 0.9,
            Kind::Hauler => 1.6,
        }
    }
    fn score(self) -> u32 {
        match self {
            Kind::Fighter => 150,
            Kind::Scout => 100,
            Kind::Hauler => 500,
        }
    }
    fn color(self) -> Color32 {
        match self {
            Kind::Fighter => MAGENTA,
            Kind::Scout => AMBER,
            Kind::Hauler => Color32::from_rgb(255, 90, 60),
        }
    }
}

struct Enemy {
    kind: Kind,
    pos: V3,
    basis: Basis,
    speed: f32,
    hp: i32,
    fire_cd: f32,
    hit: f32,
    /// 自機のまわりを回る位置のずれ
    orbit: V3,
}

struct Bolt {
    /// 自機の弾の番号（対戦で「どの弾が当たったか」を伝える）
    id: u32,
    pos: V3,
    vel: V3,
    life: f32,
    hostile: bool,
}

/// 撃墜演出: ブラックホールに吸い込まれてから爆発
struct Kill {
    pos: V3,
    start: f64,
    seed: u32,
    kind: Option<Kind>,
    basis: Basis,
    size: f32,
}

/// 吸い込みにかかる秒。そのあと爆発
const SUCK: f32 = 0.85;
/// 吸い込みのうち、穴が一点へ潰れはじめる秒
const COLLAPSE: f32 = 0.55;

struct Popup {
    pos: V3,
    start: f64,
    text: String,
}

#[derive(PartialEq)]
enum State {
    Title,
    /// 対戦相手を探す
    Lobby,
    Playing,
    Over,
}

#[derive(PartialEq, Clone, Copy)]
enum Mode {
    Solo,
    Versus,
}

/// 先に何機落とせば勝ちか
const DUEL_WIN: u32 = 5;
/// 相手から何秒届かなければ切れたとみなすか
const LINK_TIMEOUT: f64 = 5.0;
/// 対戦の場の広さ。これより外へ出ると機首が中心へ戻される
const ARENA: f32 = 140.0;

/// 対戦相手
struct Rival {
    id: u64,
    name: String,
    addr: SocketAddr,
    match_id: u32,
    last_rx: f64,
    // 最後に届いた状態
    pos: V3,
    basis: Basis,
    speed: f32,
    alive: bool,
    invuln: bool,
    rx_at: f64,
    /// 当てたときの白い光
    hit: f32,
}

impl Rival {
    /// 届いた状態から、今いるはずの位置を見込む
    fn pos_at(&self, t: f64) -> V3 {
        add(self.pos, mul(self.basis.f, self.speed * ((t - self.rx_at) as f32).clamp(0.0, 0.3)))
    }
}

/// 相手の弾。相手の機体に固定した座標で飛ぶ（向こうの画面と同じ見え方になる）
struct RemoteBolt {
    id: u32,
    lp: V3,
    lv: V3,
    life: f32,
}

/// こちらから出した申し込み
struct Challenge {
    /// 入力されたホスト名
    target: String,
    /// 引けたアドレス（引いている間は空）
    addrs: Vec<SocketAddr>,
    match_id: u32,
    since: f64,
    last: f64,
}

/// 申し込んでから返事を待つ秒
const CALL_TIMEOUT: f64 = 6.0;

/// 届いた申し込み
struct Offer {
    from: u64,
    name: String,
    addr: SocketAddr,
    match_id: u32,
    seen: f64,
}

/// 他と重ならない乱数（起動ごとに変わる）
fn fresh_u64() -> u64 {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let mut x = n ^ (std::process::id() as u64).rotate_left(32) ^ 0x9E37_79B9_7F4A_7C15;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x.max(1)
}

/// 指定した方向を向いた姿勢
fn facing(dir: V3) -> Basis {
    Basis { r: [1.0, 0.0, 0.0], u: [0.0, 1.0, 0.0], f: norm(dir) }.fix()
}

struct Shapes {
    ship: Edges,
    orb: Edges,
    hauler: Edges,
    rocks: Vec<Edges>,
}

impl Shapes {
    fn of(&self, k: Kind) -> &Edges {
        match k {
            Kind::Fighter => &self.ship,
            Kind::Scout => &self.orb,
            Kind::Hauler => &self.hauler,
        }
    }
}

/// カメラ: 世界の点をカメラの座標にして、sf-hud の Projection で画面へ写す
struct Camera {
    pos: V3,
    b: Basis,
    proj: Projection,
}

impl Camera {
    /// カメラから見た座標（Projection にそのまま渡せる形）。後ろなら None
    fn local(&self, q: V3) -> Option<V3> {
        let d = sub(q, self.pos);
        let z = -dot(d, self.b.f);
        if z > -0.25 {
            return None;
        }
        Some([dot(d, self.b.r), dot(d, self.b.u), z + 4.2])
    }

    fn screen(&self, q: V3) -> Option<(Pos2, f32)> {
        self.local(q).map(|l| self.proj.project(l))
    }

    fn size(&self, q: V3, len: f32) -> f32 {
        self.local(q).map_or(0.0, |l| self.proj.size_at(l, len))
    }
}

struct Game {
    state: State,
    rng: Rng,
    shapes: Shapes,
    // 自機
    pos: V3,
    basis: Basis,
    speed: f32,
    hull: i32,
    invuln: f32,
    fire_cd: f32,
    // カメラ（自機を少し遅れて追う）
    cam_b: Basis,
    cam_pos: V3,
    // 世界
    enemies: Vec<Enemy>,
    bolts: Vec<Bolt>,
    kills: Vec<Kill>,
    popups: Vec<Popup>,
    stars: Vec<(V3, f32)>,
    dust: Vec<V3>,
    rocks: Vec<(V3, Basis, f32, usize)>,
    // 進行
    score: u32,
    hi: u32,
    wave: u32,
    next_wave: Option<f64>,
    over_at: f64,
    hurt: f32,
    shake: f32,
    // 演出
    fx: Vec<(fx::Kind, f64)>,
    texts: fx::Texts,
    radar_center: Pos2,
    autoplay: bool,
    now: f64,
    // 対戦
    mode: Mode,
    my_id: u64,
    my_name: String,
    net: Option<net::Net>,
    net_err: String,
    challenge: Option<Challenge>,
    offer: Option<Offer>,
    rival: Option<Rival>,
    /// 対戦が終わっても結果に出せるよう相手の名前を残しておく
    rival_name: String,
    rbolts: Vec<RemoteBolt>,
    alive: bool,
    respawn_at: f64,
    wins: u32,
    losses: u32,
    next_shot: u32,
    state_tx: f64,
    duel_note: String,
    lobby_note: String,
    /// ロビーで入力中の相手のホスト名
    target_input: String,
    /// 確認用: 見つけた相手と自動で対戦する
    auto_versus: bool,
}

impl Game {
    fn new() -> Self {
        let mut rng = Rng(0x1234_5678);
        let stars = (0..700).map(|_| (rng.dir(), rng.range(0.3, 1.0))).collect();
        let dust = (0..260).map(|_| [rng.range(-30.0, 30.0), rng.range(-30.0, 30.0), rng.range(-30.0, 30.0)]).collect();
        let rocks = (0..45)
            .map(|i| {
                let p = mul(rng.dir(), rng.range(25.0, 160.0));
                let b = Basis::IDENTITY.turn(rng.range(0.0, TAU), rng.range(0.0, TAU), rng.range(0.0, TAU));
                (p, b, rng.range(1.0, 4.5), i % 6)
            })
            .collect();
        // 景色は誰が見ても同じになるよう決まった種で作り、そのあとは起動ごとに変える
        let rng = Rng(fresh_u64() as u32 | 1);
        let autoplay = std::env::var("HB_AUTOPLAY").is_ok();
        let auto_versus = std::env::var("HB_VERSUS_AUTO").is_ok();
        let mut g = Self {
            state: State::Title,
            rng,
            shapes: Shapes { ship: ship(), orb: orb(), hauler: hauler(), rocks: (0..6).map(rock).collect() },
            pos: [0.0; 3],
            basis: Basis::IDENTITY,
            speed: 10.0,
            hull: 5,
            invuln: 0.0,
            fire_cd: 0.0,
            cam_b: Basis::IDENTITY,
            cam_pos: [0.0, 1.2, 4.5],
            enemies: Vec::new(),
            bolts: Vec::new(),
            kills: Vec::new(),
            popups: Vec::new(),
            stars,
            dust,
            rocks,
            score: 0,
            hi: 0,
            wave: 0,
            next_wave: None,
            over_at: 0.0,
            hurt: 0.0,
            shake: 0.0,
            fx: Vec::new(),
            texts: fx::Texts::default(),
            radar_center: Pos2::ZERO,
            autoplay: autoplay || auto_versus,
            now: 0.0,
            mode: Mode::Solo,
            my_id: fresh_u64(),
            my_name: net::default_name(),
            net: None,
            net_err: String::new(),
            challenge: None,
            offer: None,
            rival: None,
            rival_name: String::new(),
            rbolts: Vec::new(),
            alive: true,
            respawn_at: 0.0,
            wins: 0,
            losses: 0,
            next_shot: 0,
            state_tx: 0.0,
            duel_note: String::new(),
            lobby_note: String::new(),
            target_input: std::env::var("HB_VERSUS_TARGET").unwrap_or_default(),
            auto_versus,
        };
        if auto_versus || std::env::var("HB_LOBBY").is_ok() {
            g.enter_lobby(0.0);
        } else if autoplay {
            g.start(0.0);
        }
        g
    }

    fn start(&mut self, t: f64) {
        self.leave_match(t);
        self.net = None;
        self.mode = Mode::Solo;
        self.alive = true;
        self.kills.clear();
        self.state = State::Playing;
        self.pos = [0.0; 3];
        self.basis = Basis::IDENTITY;
        self.speed = 10.0;
        self.hull = 5;
        self.invuln = 0.0;
        self.score = 0;
        self.wave = 0;
        self.enemies.clear();
        self.bolts.clear();
        self.next_wave = Some(t + 0.8);
    }

    fn spawn_wave(&mut self, t: f64) {
        self.wave += 1;
        let n = 3 + self.wave * 2;
        for i in 0..n {
            let kind = if i % 7 == 6 {
                Kind::Hauler
            } else if i % 3 == 2 {
                Kind::Scout
            } else {
                Kind::Fighter
            };
            let pos = add(self.pos, mul(self.rng.dir(), self.rng.range(45.0, 75.0)));
            let basis = Basis::IDENTITY.steer(sub(self.pos, pos), PI);
            let orbit = mul(self.rng.dir(), self.rng.range(6.0, 14.0));
            let (speed, hp) = match kind {
                Kind::Fighter => (11.0 + self.wave as f32 * 0.5, 2),
                Kind::Scout => (14.0 + self.wave as f32 * 0.5, 1),
                Kind::Hauler => (6.0, 8),
            };
            self.enemies.push(Enemy { kind, pos, basis, speed, hp, fire_cd: self.rng.range(1.0, 3.0), hit: 0.0, orbit });
        }
        self.texts.found = format!("WAVE {}", self.wave);
        self.texts.found_many = "{n} HOSTILES INBOUND".into();
        self.texts.found_one = "1 HOSTILE INBOUND".into();
        self.fx.push((fx::Kind::Found(n as usize), t));
    }

    fn kill(&mut self, i: usize, t: f64) {
        let e = self.enemies.remove(i);
        self.score += e.kind.score();
        self.popups.push(Popup { pos: e.pos, start: t, text: format!("+{}", e.kind.score()) });
        let seed = (t * 1000.0) as u32 ^ (i as u32 * 7919);
        self.kills.push(Kill { pos: e.pos, start: t, seed, kind: Some(e.kind), basis: e.basis, size: e.kind.radius() * 1.4 });
        self.shake = self.shake.max(0.4);
    }

    fn damage(&mut self, t: f64) {
        if self.invuln > 0.0 || self.state != State::Playing {
            return;
        }
        self.hull -= 1;
        self.invuln = 1.2;
        self.hurt = 1.0;
        self.shake = 1.0;
        if self.hull <= 0 && self.mode == Mode::Versus {
            self.alive = false;
            self.respawn_at = t + 3.0;
            self.losses += 1;
            self.kills.push(Kill { pos: self.pos, start: t, seed: (t * 977.0) as u32, kind: None, basis: self.basis, size: 2.5 });
            let msg = Msg::Dead { pos: self.pos, r: self.basis.r, u: self.basis.u };
            self.send_rival(&msg, true, t);
            self.check_duel_end(t);
        } else if self.hull <= 0 {
            self.state = State::Over;
            self.over_at = t;
            self.hi = self.hi.max(self.score);
            self.kills.push(Kill { pos: self.pos, start: t, seed: 4242, kind: None, basis: self.basis, size: 2.5 });
            self.texts.not_found = "MISSION FAILED".into();
            self.texts.not_found_hint = "PRESS ENTER TO RELAUNCH".into();
            self.fx.push((fx::Kind::NotFound, t + 2.6));
        }
    }

    // ---- 対戦 ------------------------------------------------------------------

    /// 対戦相手を探す画面へ
    fn enter_lobby(&mut self, t: f64) {
        self.leave_match(t);
        self.state = State::Lobby;
        self.mode = Mode::Solo;
        self.alive = true;
        self.challenge = None;
        self.offer = None;
        self.enemies.clear();
        self.bolts.clear();
        self.next_wave = None;
        if self.net.is_none() {
            match net::Net::start(self.my_id) {
                Ok(n) => {
                    self.net = Some(n);
                    self.net_err.clear();
                }
                Err(e) => self.net_err = e,
            }
        }
    }

    /// 対戦をやめて相手に知らせる
    fn leave_match(&mut self, t: f64) {
        if let Some(r) = self.rival.take()
            && let Some(n) = &mut self.net
        {
            n.send(r.addr, r.match_id, &Msg::Leave, false, t);
        }
        self.rbolts.clear();
    }

    fn send_rival(&mut self, msg: &Msg, reliable: bool, t: f64) {
        if let (Some(r), Some(n)) = (&self.rival, &mut self.net) {
            n.send(r.addr, r.match_id, msg, reliable, t);
        }
    }

    /// 入力されたホスト名を引いて申し込む
    fn call(&mut self, t: f64) {
        let Some(n) = &mut self.net else { return };
        let target = self.target_input.trim().to_string();
        let match_id = (fresh_u64() as u32).max(1);
        self.lobby_note.clear();
        let addrs = match n.lookup(&target) {
            net::Lookup::Found(a) => a,
            net::Lookup::Pending => Vec::new(),
            net::Lookup::Failed(e) => {
                self.lobby_note = e;
                return;
            }
        };
        self.challenge = Some(Challenge { target, addrs, match_id, since: t, last: t - 1.0 });
    }

    fn cancel_call(&mut self) {
        self.challenge = None;
        if let Some(n) = &mut self.net {
            n.cancel_lookup();
        }
    }

    fn accept(&mut self, t: f64) {
        let Some(o) = self.offer.take() else { return };
        if let Some(n) = &mut self.net {
            n.send(o.addr, o.match_id, &Msg::Accept { name: self.my_name.clone() }, true, t);
        }
        self.begin_match(o.from, o.name, o.addr, o.match_id, t);
    }

    fn decline(&mut self, t: f64) {
        let Some(o) = self.offer.take() else { return };
        if let Some(n) = &mut self.net {
            n.send(o.addr, o.match_id, &Msg::Decline, false, t);
        }
    }

    fn begin_match(&mut self, id: u64, name: String, addr: SocketAddr, match_id: u32, t: f64) {
        // id の小さい方が手前、大きい方が奥から、向かい合って始める
        let side = if self.my_id < id { 1.0 } else { -1.0 };
        let mine = [3.0 * side, 0.0, 40.0 * side];
        let theirs = [-3.0 * side, 0.0, -40.0 * side];
        self.mode = Mode::Versus;
        self.state = State::Playing;
        self.alive = true;
        self.hull = 5;
        self.invuln = 1.5;
        self.speed = 10.0;
        self.pos = mine;
        self.basis = facing(sub(theirs, mine));
        self.cam_b = self.basis;
        self.cam_pos = add(add(self.pos, mul(self.basis.f, -4.6)), mul(self.basis.u, 1.3));
        self.wins = 0;
        self.losses = 0;
        self.score = 0;
        self.wave = 0;
        self.next_wave = None;
        self.enemies.clear();
        self.bolts.clear();
        self.rbolts.clear();
        self.kills.clear();
        self.challenge = None;
        self.offer = None;
        self.duel_note.clear();
        let basis = facing(sub(mine, theirs));
        self.rival_name = name.clone();
        self.rival = Some(Rival { id, name: name.clone(), addr, match_id, last_rx: t, pos: theirs, basis, speed: 10.0, alive: true, invuln: true, rx_at: t, hit: 0.0 });
        self.texts.found = "DUEL START".into();
        self.texts.found_one = format!("VS {name}  -  FIRST TO {DUEL_WIN}");
        self.fx.push((fx::Kind::Found(1), t));
    }

    fn respawn(&mut self, t: f64) {
        // 相手から離れたところに出る
        let around = self.rival.as_ref().map_or([0.0; 3], |r| r.pos_at(t));
        let mut pos = add(around, mul(self.rng.dir(), 60.0));
        if len(pos) > ARENA * 0.8 {
            pos = mul(norm(pos), ARENA * 0.8);
        }
        self.pos = pos;
        self.basis = facing(sub(around, pos));
        self.cam_b = self.basis;
        self.cam_pos = add(add(self.pos, mul(self.basis.f, -4.6)), mul(self.basis.u, 1.3));
        self.alive = true;
        self.hull = 5;
        self.invuln = 2.0;
        self.speed = 10.0;
        self.bolts.retain(|b| b.hostile);
    }

    fn check_duel_end(&mut self, t: f64) {
        if self.wins < DUEL_WIN && self.losses < DUEL_WIN {
            return;
        }
        self.state = State::Over;
        self.over_at = t;
        if self.wins >= DUEL_WIN {
            self.duel_note = "VICTORY".into();
            self.texts.found = "VICTORY".into();
            self.texts.found_one = format!("{} - {}", self.wins, self.losses);
            self.fx.push((fx::Kind::Found(1), t + 1.2));
        } else {
            self.duel_note = "DEFEAT".into();
            self.texts.not_found = "DEFEAT".into();
            self.texts.not_found_hint = format!("{} - {}", self.wins, self.losses);
            self.fx.push((fx::Kind::NotFound, t + 1.5));
        }
    }

    /// 相手がいなくなった
    fn link_lost(&mut self, t: f64, why: &str) {
        self.rival = None;
        self.rbolts.clear();
        if self.state == State::Playing {
            self.state = State::Over;
            self.over_at = t - 2.0;
            self.duel_note = why.into();
            self.texts.not_found = why.into();
            self.texts.not_found_hint = String::new();
            self.fx.push((fx::Kind::NotFound, t));
        }
    }

    /// 届いたパケットを処理し、申し込みの送り直しや切断の判定をする
    fn pump_net(&mut self, t: f64) {
        let Some(n) = &mut self.net else { return };
        let msgs = n.poll(t);
        for m in msgs {
            self.on_msg(m, t);
        }
        if self.state == State::Lobby {
            // ホスト名を引いている途中なら結果を見る
            if self.challenge.as_ref().is_some_and(|c| c.addrs.is_empty())
                && let Some(n) = &mut self.net
            {
                match n.poll_lookup() {
                    Some(net::Lookup::Found(a)) => {
                        let c = self.challenge.as_mut().unwrap();
                        c.addrs = a;
                        c.since = t;
                        c.last = t - 1.0;
                    }
                    Some(net::Lookup::Failed(e)) => {
                        let c = self.challenge.take().unwrap();
                        self.lobby_note = format!("{e}: {}", c.target);
                    }
                    _ => {}
                }
            }
            // 引けないまま時間が過ぎたら（mDNS の返事が来ないとき）あきらめる
            if let Some(c) = self.challenge.take_if(|c| c.addrs.is_empty() && t - c.since > 4.0) {
                if let Some(n) = &mut self.net {
                    n.cancel_lookup();
                }
                self.lobby_note = format!("HOST NOT FOUND: {}", c.target);
            }
            if let Some(c) = self.challenge.take_if(|c| !c.addrs.is_empty() && t - c.since > CALL_TIMEOUT) {
                self.lobby_note = format!("NO RESPONSE FROM {}", c.target);
            }
            // 返事が来るまで申し込みを送り続ける（引けたアドレス全部へ）
            if let Some(c) = &mut self.challenge
                && !c.addrs.is_empty()
                && t - c.last > 0.5
                && let Some(n) = &mut self.net
            {
                c.last = t;
                let msg = Msg::Invite { name: self.my_name.clone() };
                for a in c.addrs.clone() {
                    n.send(a, c.match_id, &msg, false, t);
                }
            }
            if self.offer.as_ref().is_some_and(|o| t - o.seen > 2.0) {
                self.offer = None;
            }
            // 確認用: HB_VERSUS_TARGET の相手へ自動で申し込む
            if self.auto_versus && self.challenge.is_none() && self.offer.is_none() && self.lobby_note.is_empty() && !self.target_input.is_empty() && t > 1.0 {
                self.call(t);
            }
        }
        if self.state == State::Playing && self.rival.as_ref().is_some_and(|r| t - r.last_rx > LINK_TIMEOUT) {
            self.link_lost(t, "SIGNAL LOST");
        }
    }

    fn on_msg(&mut self, m: net::Incoming, t: f64) {
        match m.msg {
            Msg::Invite { name } => {
                if self.state == State::Lobby {
                    // お互いに申し込んでいたら、id の小さい方が承諾する
                    if self.challenge.as_ref().is_some_and(|c| c.addrs.iter().any(|a| a.ip() == m.addr.ip())) {
                        if self.my_id < m.from {
                            self.offer = Some(Offer { from: m.from, name, addr: m.addr, match_id: m.match_id, seen: t });
                            self.accept(t);
                        }
                        return;
                    }
                    if self.offer.as_ref().is_none_or(|o| o.from == m.from) {
                        self.offer = Some(Offer { from: m.from, name, addr: m.addr, match_id: m.match_id, seen: t });
                        if self.auto_versus {
                            self.accept(t);
                        }
                    }
                } else if self.rival.as_ref().is_none_or(|r| r.id != m.from)
                    && let Some(n) = &mut self.net
                {
                    // ほかの人と対戦中
                    n.send(m.addr, m.match_id, &Msg::Decline, false, t);
                }
            }
            Msg::Accept { name } => {
                let ours = self.challenge.as_ref().is_some_and(|c| c.match_id == m.match_id);
                if self.state == State::Lobby && ours {
                    self.begin_match(m.from, name, m.addr, m.match_id, t);
                } else if self.rival.as_ref().is_none_or(|r| r.id != m.from)
                    && let Some(n) = &mut self.net
                {
                    n.send(m.addr, m.match_id, &Msg::Leave, false, t);
                }
            }
            Msg::Decline => {
                if self.challenge.as_ref().is_some_and(|c| c.match_id == m.match_id) {
                    let who = self.challenge.take().map(|c| c.target).unwrap_or_default();
                    self.lobby_note = format!("{who} IS BUSY");
                }
            }
            Msg::Ack { .. } => {}
            msg => {
                // ここから先は対戦中の相手からのものだけ
                let Some(r) = self.rival.as_mut().filter(|r| r.id == m.from && r.match_id == m.match_id) else { return };
                r.last_rx = t;
                r.addr = m.addr;
                match msg {
                    Msg::Leave => self.link_lost(t, "RIVAL LEFT"),
                    Msg::State { pos, r: rr, u, speed, alive, invuln } => {
                        r.pos = pos;
                        r.basis = Basis { r: rr, u, f: cross(u, rr) }.fix();
                        r.speed = speed;
                        r.alive = alive;
                        r.invuln = invuln;
                        r.rx_at = t;
                    }
                    Msg::Shot { id, lp, lv } => {
                        if r.alive {
                            self.rbolts.push(RemoteBolt { id, lp, lv, life: 1.6 });
                        }
                    }
                    Msg::Hit { id } => {
                        self.rbolts.retain(|b| b.id != id);
                        if self.state == State::Playing && self.alive {
                            self.damage(t);
                        }
                    }
                    Msg::Dead { pos, r: rr, u } => {
                        r.alive = false;
                        let basis = Basis { r: rr, u, f: cross(u, rr) }.fix();
                        self.rbolts.clear();
                        self.wins += 1;
                        self.popups.push(Popup { pos, start: t, text: "SPLASH ONE".into() });
                        self.kills.push(Kill { pos, start: t, seed: (t * 1000.0) as u32, kind: Some(Kind::Fighter), basis, size: Kind::Fighter.radius() * 1.4 });
                        self.shake = self.shake.max(0.4);
                        self.check_duel_end(t);
                    }
                    _ => {}
                }
            }
        }
    }

    fn nose(&self) -> V3 {
        add(self.pos, self.basis.apply([0.0, 0.0, 1.1]))
    }

    /// 弾が当たるように狙う位置（敵の未来位置）
    fn lead_of(&self, pos: V3, f: V3, speed: f32) -> V3 {
        let d = len(sub(pos, self.pos));
        add(pos, mul(f, speed * d / BOLT_SPEED))
    }

    /// 狙う相手（位置・向き・速さ）。ひとりでは敵機、対戦では相手
    fn targets(&self) -> Vec<(V3, V3, f32)> {
        let mut v: Vec<(V3, V3, f32)> = self.enemies.iter().map(|e| (e.pos, e.basis.f, e.speed)).collect();
        if let Some(r) = self.rival.as_ref().filter(|r| r.alive) {
            v.push((r.pos_at(self.now), r.basis.f, r.speed));
        }
        v
    }

    fn update(&mut self, ctx: &Context, t: f64, dt: f32) {
        let input = ctx.input(|i| {
            let k = |a: Key, b: Key| if i.key_down(a) || i.key_down(b) { 1.0 } else { 0.0 };
            (
                k(Key::W, Key::ArrowUp) - k(Key::S, Key::ArrowDown),
                k(Key::D, Key::ArrowRight) - k(Key::A, Key::ArrowLeft),
                k(Key::E, Key::E) - k(Key::Q, Key::Q),
                i.modifiers.shift,
                i.key_down(Key::Space) || i.pointer.primary_down(),
                i.key_pressed(Key::Enter),
            )
        });
        let (mut pitch, mut yaw, roll, boost, mut fire, enter) = input;
        let (esc, versus_key) = ctx.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::V)));
        self.now = t;

        match self.state {
            State::Title if enter => self.start(t),
            State::Title if versus_key => self.enter_lobby(t),
            State::Over if enter && self.mode == Mode::Versus => self.enter_lobby(t),
            State::Over if enter => self.start(t),
            State::Lobby if esc => {
                self.net = None;
                self.state = State::Title;
            }
            State::Lobby if enter && self.offer.is_some() => self.accept(t),
            State::Playing if esc && self.mode == Mode::Versus => self.enter_lobby(t),
            _ => {}
        }
        self.pump_net(t);
        let playing = self.state == State::Playing;
        if self.autoplay && playing {
            (pitch, yaw, fire) = self.autopilot(t);
        }
        // 対戦: やられたら少し待って生き返る
        if playing && self.mode == Mode::Versus && !self.alive && t >= self.respawn_at {
            self.respawn(t);
        }

        if playing && self.alive {
            // 自機の弾は機体に固定した座標で飛ばす（旋回しても主観的にまっすぐ進む）。
            // 旋回・前進の前に機体から見た位置と速度を覚えておき、あとで新しい姿勢で戻す
            let (old_pos, old_b) = (self.pos, self.basis);
            let to_local = |v: V3| [dot(v, old_b.r), dot(v, old_b.u), dot(v, old_b.f)];
            let carried: Vec<(V3, V3)> =
                self.bolts.iter().filter(|b| !b.hostile).map(|b| (to_local(sub(b.pos, old_pos)), to_local(b.vel))).collect();
            self.basis = self.basis.turn(pitch * 1.5 * dt, yaw * 1.3 * dt, roll * 2.2 * dt);
            let want = if boost { 22.0 } else { 11.0 };
            self.speed += (want - self.speed) * (1.0 - (-3.0 * dt).exp());
            if self.mode == Mode::Versus && len(self.pos) > ARENA {
                // 場の外へ出たら中心へ機首を戻す
                self.basis = self.basis.steer(mul(self.pos, -1.0), 1.4 * dt);
            }
            self.pos = add(self.pos, mul(self.basis.f, self.speed * dt));
            for (b, (lp, lv)) in self.bolts.iter_mut().filter(|b| !b.hostile).zip(carried) {
                // 速度に含めた自機の前進分は機体と一緒に動くので差し引く
                b.pos = add(self.pos, self.basis.apply(lp));
                b.vel = self.basis.apply(lv);
                b.pos = sub(b.pos, mul(self.basis.f, self.speed * dt));
            }
            self.invuln = (self.invuln - dt).max(0.0);
            self.fire_cd -= dt;
            if fire && self.fire_cd <= 0.0 {
                self.fire_cd = 0.09;
                self.fire();
            }
            if self.mode == Mode::Versus && t - self.state_tx > 1.0 / 30.0 {
                self.state_tx = t;
                let msg = Msg::State { pos: self.pos, r: self.basis.r, u: self.basis.u, speed: self.speed, alive: true, invuln: self.invuln > 0.0 };
                self.send_rival(&msg, false, t);
            }
        } else if playing && self.mode == Mode::Versus {
            // やられている間も「やられている」ことを伝え続ける
            if t - self.state_tx > 0.2 {
                self.state_tx = t;
                let msg = Msg::State { pos: self.pos, r: self.basis.r, u: self.basis.u, speed: 0.0, alive: false, invuln: true };
                self.send_rival(&msg, false, t);
            }
        } else if matches!(self.state, State::Title | State::Lobby) {
            // タイトル画面ではゆっくり漂う
            self.basis = self.basis.turn(0.0, 0.12 * dt, 0.03 * dt);
            self.pos = add(self.pos, mul(self.basis.f, 4.0 * dt));
        }

        // カメラは自機の後ろ上から、少し遅れて追う
        let k = 1.0 - (-7.0 * dt).exp();
        if self.state != State::Over && self.alive {
            self.cam_b = Basis { r: lerp3(self.cam_b.r, self.basis.r, k), u: lerp3(self.cam_b.u, self.basis.u, k), f: lerp3(self.cam_b.f, self.basis.f, k) }.fix();
            let want = add(add(self.pos, mul(self.cam_b.f, -4.6)), mul(self.cam_b.u, 1.3));
            self.cam_pos = lerp3(self.cam_pos, want, 1.0 - (-14.0 * dt).exp());
        }

        if let Some(at) = self.next_wave
            && t >= at
            && playing
            && self.mode == Mode::Solo
        {
            self.next_wave = None;
            self.spawn_wave(t);
        }

        // 敵
        let player = self.pos;
        let mut shots = Vec::new();
        for e in &mut self.enemies {
            let target = add(player, e.orbit);
            let to = sub(target, e.pos);
            let turn = match e.kind {
                Kind::Scout => 1.6,
                Kind::Fighter => 1.1,
                Kind::Hauler => 0.4,
            };
            e.basis = e.basis.steer(to, turn * dt);
            e.pos = add(e.pos, mul(e.basis.f, e.speed * dt));
            e.hit = (e.hit - dt * 4.0).max(0.0);
            e.fire_cd -= dt;
            let to_p = sub(player, e.pos);
            let d = len(to_p);
            if playing && e.fire_cd <= 0.0 && d < 55.0 && dot(e.basis.f, norm(to_p)) > 0.93 && e.kind != Kind::Hauler {
                e.fire_cd = match e.kind {
                    Kind::Scout => 1.6,
                    _ => 1.0,
                };
                shots.push(Bolt { id: 0, pos: add(e.pos, mul(e.basis.f, 1.0)), vel: mul(norm(to_p), 34.0), life: 2.5, hostile: true });
            }
            // 近づきすぎたら離れていく
            if d < 5.0 {
                e.orbit = mul(e.orbit, -1.0);
            }
        }
        self.bolts.extend(shots);

        // 弾
        for b in &mut self.bolts {
            b.pos = add(b.pos, mul(b.vel, dt));
            b.life -= dt;
        }
        // 相手の弾（相手の機体に固定した座標で進める）
        if let Some(r) = &mut self.rival {
            r.hit = (r.hit - dt * 4.0).max(0.0);
            for b in &mut self.rbolts {
                b.lp = add(b.lp, mul(sub(b.lv, [0.0, 0.0, r.speed]), dt));
                b.life -= dt;
            }
        }
        self.rbolts.retain(|b| b.life > 0.0);
        let rival_at = self.rival.as_ref().filter(|r| r.alive && !r.invuln).map(|r| r.pos_at(t));
        let mut landed = Vec::new();
        let mut dead = Vec::new();
        let mut hurt = false;
        for (bi, b) in self.bolts.iter().enumerate() {
            // 対戦: 当たったかは撃った側が決めて相手へ伝える
            if !b.hostile
                && let Some(rp) = rival_at
                && len(sub(rp, b.pos)) < 1.3
            {
                landed.push(b.id);
                dead.push(bi);
                continue;
            }
            if b.hostile {
                if playing && len(sub(b.pos, self.pos)) < 0.9 {
                    hurt = true;
                    dead.push(bi);
                }
                continue;
            }
            if let Some(ei) = self.enemies.iter().position(|e| len(sub(e.pos, b.pos)) < e.kind.radius()) {
                self.enemies[ei].hp -= 1;
                self.enemies[ei].hit = 1.0;
                dead.push(bi);
            }
        }
        for bi in dead.into_iter().rev() {
            self.bolts.remove(bi);
        }
        self.bolts.retain(|b| b.life > 0.0);
        for id in landed {
            if let Some(r) = &mut self.rival {
                r.hit = 1.0;
            }
            self.send_rival(&Msg::Hit { id }, true, t);
        }
        if hurt {
            self.damage(t);
        }
        // 体当たり
        if playing
            && let Some(ei) = self.enemies.iter().position(|e| len(sub(e.pos, self.pos)) < e.kind.radius() + 0.6)
        {
            self.enemies[ei].hp = 0;
            self.damage(t);
        }
        while let Some(i) = self.enemies.iter().position(|e| e.hp <= 0) {
            self.kill(i, t);
        }
        if playing && self.mode == Mode::Solo && self.enemies.is_empty() && self.next_wave.is_none() {
            self.next_wave = Some(t + 2.5);
        }

        self.kills.retain(|k| ((t - k.start) as f32) < SUCK + EXPLOSION_SECS);
        self.popups.retain(|p| t - p.start < 1.2);
        self.hurt = (self.hurt - dt * 1.5).max(0.0);
        self.shake = (self.shake - dt * 2.0).max(0.0);

        // 塵は自機のまわりの箱の中で回り込む
        for d in &mut self.dust {
            for k in 0..3 {
                let rel = d[k] - self.pos[k];
                d[k] = self.pos[k] + (rel + 30.0).rem_euclid(60.0) - 30.0;
            }
        }
    }

    fn fire(&mut self) {
        let nose = self.nose();
        // 狙いやすいように、機首の正面近くの敵へ少しだけ寄せる
        let mut dir = self.basis.f;
        let mut best = 0.995;
        for (pos, f, speed) in self.targets() {
            let lead = self.lead_of(pos, f, speed);
            let to = norm(sub(lead, nose));
            let c = dot(to, self.basis.f);
            if c > best && len(sub(lead, nose)) < 90.0 {
                best = c;
                dir = to;
            }
        }
        for side in [-0.35_f32, 0.35] {
            let from = add(nose, self.basis.apply([side, -0.05, -0.6]));
            let vel = add(mul(dir, BOLT_SPEED), mul(self.basis.f, self.speed));
            self.next_shot += 1;
            let id = self.next_shot;
            self.bolts.push(Bolt { id, pos: from, vel, life: 1.6, hostile: false });
            if self.mode == Mode::Versus {
                let b = self.basis;
                let local = |v: V3| [dot(v, b.r), dot(v, b.u), dot(v, b.f)];
                let msg = Msg::Shot { id, lp: local(sub(from, self.pos)), lv: local(vel) };
                self.send_rival(&msg, false, self.now);
            }
        }
    }

    /// 見本用の自動操縦: 一番近い敵の未来位置へ機首を向けて撃つ。
    /// 撃墜した直後は演出が画面から外れないよう、しばらくまっすぐ飛ぶ
    fn autopilot(&self, t: f64) -> (f32, f32, bool) {
        if self.kills.iter().any(|k| k.kind.is_some() && ((t - k.start) as f32) < SUCK + 1.4) {
            return (0.0, 0.0, false);
        }
        let Some((pos, f, speed)) = self.targets().into_iter().min_by(|a, b| len(sub(a.0, self.pos)).total_cmp(&len(sub(b.0, self.pos)))) else {
            return (0.0, 0.3, false);
        };
        let d = sub(self.lead_of(pos, f, speed), self.pos);
        let (x, y, z) = (dot(d, self.basis.r), dot(d, self.basis.u), dot(d, self.basis.f));
        let n = len(d).max(1.0);
        if z < 0.0 {
            return (0.0, 1.0, false);
        }
        ((y / n * 6.0).clamp(-1.0, 1.0), (x / n * 6.0).clamp(-1.0, 1.0), z / n > 0.97)
    }
}

const BOLT_SPEED: f32 = 70.0;

// ---- 描画 ----------------------------------------------------------------------

/// なめらかな光のにじみ
fn glow(p: &egui::Painter, pos: Pos2, r: f32, col: Color32, a: f32) {
    let n = (r / 5.0).clamp(8.0, 30.0) as u32;
    for k in 0..n {
        let u = k as f32 / n as f32;
        p.circle_filled(pos, r * (0.15 + 0.85 * (1.0 - u).powf(1.6)), hud::alpha(col, a * 0.8 / n as f32));
    }
}

fn draw_edges(p: &egui::Painter, cam: &Camera, edges: &Edges, pos: V3, b: &Basis, scale: f32, color: Color32, a: f32) {
    let dist = len(sub(pos, cam.pos));
    let fade = a * (1.0 - (dist - 60.0) / 120.0).clamp(0.15, 1.0);
    for (e0, e1) in edges {
        let w0 = add(pos, b.apply(mul(*e0, scale)));
        let w1 = add(pos, b.apply(mul(*e1, scale)));
        if let (Some((s0, _)), Some((s1, _))) = (cam.screen(w0), cam.screen(w1)) {
            p.line_segment([s0, s1], Stroke::new(3.5_f32, hud::alpha(color, 0.12 * fade)));
            p.line_segment([s0, s1], Stroke::new(1.3_f32, hud::alpha(color, fade)));
        }
    }
}

impl Game {
    fn draw_world(&mut self, p: &egui::Painter, rect: Rect, t: f64) {
        let tf = t as f32;
        p.rect_filled(rect, 0.0, hud::BG);
        let shake = vec2((tf * 71.0).sin(), (tf * 53.0).cos()) * 9.0 * self.shake * self.shake;
        // 横 70° くらいの視野
        let proj = Projection::new(rect.center() + shake, rect.width() / 5.9, 0.0, 0.0);
        let cam = Camera { pos: self.cam_pos, b: self.cam_b, proj };

        // 遠くの星雲と星（向きだけで決まる）
        for (dir, col) in [([0.6_f32, 0.3, -0.7], MAGENTA), ([-0.8, -0.2, 0.3], CYAN), ([0.1, 0.9, 0.4], AMBER)] {
            if let Some((s, _)) = cam.screen(add(cam.pos, mul(norm(dir), 800.0))) {
                glow(p, s, rect.height() * 0.6, col, 0.35);
            }
        }
        for (dir, b) in &self.stars {
            if let Some((s, _)) = cam.screen(add(cam.pos, mul(*dir, 900.0)))
                && rect.contains(s)
            {
                p.circle_filled(s, 0.6 + 0.9 * b, hud::alpha(Color32::WHITE, 0.3 + 0.6 * b));
            }
        }
        // 流れる塵（近いほど大きく速く見える）
        for d in &self.dust {
            if let Some((s, _)) = cam.screen(*d) {
                let dist = len(sub(*d, cam.pos));
                let a = (1.0 - dist / 30.0).clamp(0.0, 1.0);
                p.circle_filled(s, (cam.size(*d, 0.05)).clamp(0.5, 2.5), hud::alpha(CYAN_DIM.lerp_to_gamma(TEXT, 0.5), a * 0.8));
            }
        }
        // 小惑星
        for (pos, b, s, i) in &self.rocks {
            draw_edges(p, &cam, &self.shapes.rocks[*i], *pos, b, *s, Color32::from_rgb(90, 110, 130), 0.5);
        }

        // 敵（遠い順）
        let mut order: Vec<usize> = (0..self.enemies.len()).collect();
        order.sort_by(|a, b| len(sub(self.enemies[*b].pos, cam.pos)).total_cmp(&len(sub(self.enemies[*a].pos, cam.pos))));
        for i in order {
            let e = &self.enemies[i];
            let col = e.kind.color().lerp_to_gamma(Color32::WHITE, e.hit);
            draw_edges(p, &cam, self.shapes.of(e.kind), e.pos, &e.basis, e.kind.radius() * 0.9, col, 1.0);
            // エンジンの光
            if let Some((s, _)) = cam.screen(add(e.pos, e.basis.apply([0.0, 0.0, -0.8 * e.kind.radius()]))) {
                glow(p, s, cam.size(e.pos, 0.6).clamp(3.0, 30.0), e.kind.color(), 0.7);
            }
        }

        // 撃墜演出: 吸い込み → 爆発
        for k in &self.kills {
            let age = (t - k.start) as f32;
            let Some(local) = cam.local(k.pos) else { continue };
            if age < SUCK {
                // 素早く開き、機体を飲み込んだら加速しながら一点へ潰れる
                let open = ease(age / 0.15);
                let c = ((age - COLLAPSE) / (SUCK - COLLAPSE)).clamp(0.0, 1.0);
                let collapse = 1.0 - c * c * c;
                let hole = BlackHole {
                    center: local,
                    radius: 0.45 * k.size * (0.4 + 0.6 * open) * collapse.max(0.03),
                    tilt: 0.35,
                    strength: open * (0.3 + 0.7 * collapse),
                    particles: 1500,
                };
                space::black_hole(p, &cam.proj, &hole, t);
                // 機体が回りながら縮んで穴へ落ちる
                if let Some(kind) = k.kind {
                    let shrink = 1.0 - ease(age / COLLAPSE);
                    if shrink > 0.02 {
                        let a = age * 1.7;
                        let spin = k.basis.turn(a * a * 6.0, a * 3.0, a * a * 9.0);
                        let col = kind.color().lerp_to_gamma(Color32::WHITE, ease(age / COLLAPSE));
                        draw_edges(p, &cam, self.shapes.of(kind), k.pos, &spin, kind.radius() * 0.9 * shrink, col, shrink);
                    }
                }
            } else {
                space::explosion(p, &cam.proj, local, k.size, age - SUCK, k.seed);
            }
        }

        // 対戦相手
        if let Some(r) = self.rival.as_ref().filter(|r| r.alive) {
            let rp = r.pos_at(t);
            let blink = r.invuln && (tf * 16.0).fract() < 0.5;
            if !blink {
                let col = Kind::Fighter.color().lerp_to_gamma(Color32::WHITE, r.hit);
                draw_edges(p, &cam, &self.shapes.ship, rp, &r.basis, 0.9, col, 1.0);
            }
            for x in [-0.17_f32, 0.17] {
                if let Some((s, _)) = cam.screen(add(rp, r.basis.apply([x * 0.9, 0.03, -0.75]))) {
                    glow(p, s, cam.size(rp, 0.5).clamp(4.0, 26.0), MAGENTA, 0.9);
                    p.circle_filled(s, 2.0, Color32::WHITE);
                }
            }
        }

        // 弾（線は使わず、光の粒と短い残像の粒）
        let mut all: Vec<(V3, V3, bool)> = self.bolts.iter().map(|b| (b.pos, b.vel, b.hostile)).collect();
        if let Some(r) = &self.rival {
            let rp = r.pos_at(t);
            all.extend(self.rbolts.iter().map(|b| (add(rp, r.basis.apply(b.lp)), r.basis.apply(b.lv), true)));
        }
        for (pos, vel, hostile) in all {
            let col = if hostile { MAGENTA } else { CYAN };
            for j in 0..4 {
                let q = sub(pos, mul(vel, j as f32 * 0.006));
                if let Some((s, _)) = cam.screen(q) {
                    let r = cam.size(q, 0.12).clamp(1.0, 6.0) * (1.0 - j as f32 * 0.2);
                    if j == 0 {
                        glow(p, s, r * 4.0, col, 0.9);
                        p.circle_filled(s, r * 0.6, Color32::WHITE);
                    } else {
                        p.circle_filled(s, r * 0.5, hud::alpha(col, 0.6 - j as f32 * 0.15));
                    }
                }
            }
        }

        // 自機
        if self.state != State::Over && self.alive {
            let blink = self.invuln > 0.0 && (tf * 16.0).fract() < 0.5;
            if !blink {
                draw_edges(p, &cam, &self.shapes.ship, self.pos, &self.basis, 0.9, CYAN, 1.0);
            }
            for x in [-0.17_f32, 0.17] {
                if let Some((s, _)) = cam.screen(add(self.pos, self.basis.apply([x * 0.9, 0.03, -0.75]))) {
                    let boost = (self.speed - 11.0) / 11.0;
                    glow(p, s, 14.0 + 16.0 * boost + 3.0 * (tf * 30.0).sin(), CYAN, 1.0);
                    p.circle_filled(s, 2.5, Color32::WHITE);
                }
            }
        }

        // 得点の表示
        for pu in &self.popups {
            let age = (t - pu.start) as f32;
            if let Some((s, _)) = cam.screen(pu.pos) {
                p.text(s - vec2(0.0, 30.0 + age * 40.0), Align2::CENTER_CENTER, &pu.text, FontId::monospace(18.0), hud::alpha(AMBER, 1.0 - age / 1.2));
            }
        }

        if self.state == State::Playing && self.alive {
            self.draw_targets(p, &cam, rect, t);
        }

        // 被弾: 赤く染まる
        if self.hurt > 0.0 {
            p.rect_filled(rect, 0.0, hud::alpha(Color32::from_rgb(255, 30, 60), 0.28 * self.hurt));
        }
    }

    /// 照準、敵の囲み枠と未来位置、画面外の敵の矢印
    fn draw_targets(&self, p: &egui::Painter, cam: &Camera, rect: Rect, t: f64) {
        let tf = t as f32;
        // 照準（機首の少し先）
        if let Some((s, _)) = cam.screen(add(self.pos, mul(self.basis.f, 40.0))) {
            for k in 0..12 {
                let a = k as f32 / 12.0 * TAU;
                p.circle_filled(s + vec2(a.cos(), a.sin()) * 16.0, 1.4, hud::alpha(CYAN, 0.8));
            }
            p.circle_filled(s, 2.0, CYAN);
        }
        let inner = rect.shrink(40.0);
        // (位置, 向き, 速さ, 大きさ, 色, 名前)
        let mut list: Vec<(V3, V3, f32, f32, Color32, Option<&str>)> =
            self.enemies.iter().map(|e| (e.pos, e.basis.f, e.speed, e.kind.radius(), e.kind.color(), None)).collect();
        if let Some(r) = self.rival.as_ref().filter(|r| r.alive) {
            list.push((r.pos_at(t), r.basis.f, r.speed, 1.0, MAGENTA, Some(r.name.as_str())));
        }
        for (pos, f, speed, radius, col, name) in list {
            match cam.screen(pos).filter(|(s, _)| inner.contains(*s)) {
                Some((s, _)) => {
                    let r = cam.size(pos, radius * 1.3).clamp(12.0, 80.0);
                    hud::paint_brackets(p, Rect::from_center_size(s, vec2(r, r) * 2.0), hud::alpha(col, 0.9), r * 0.4);
                    let d = len(sub(pos, self.pos));
                    p.text(s + vec2(r + 4.0, -r), Align2::LEFT_TOP, format!("{d:.0}"), FontId::monospace(11.0), hud::alpha(col, 0.9));
                    if let Some(name) = name {
                        p.text(s + vec2(0.0, r + 6.0), Align2::CENTER_TOP, name, FontId::monospace(12.0), hud::alpha(col, 0.9));
                    }
                    if let Some((l, _)) = cam.screen(self.lead_of(pos, f, speed)) {
                        p.circle_stroke(l, 5.0, Stroke::new(1.5_f32, hud::alpha(col, 0.8)));
                    }
                }
                None => {
                    // 画面の端に、敵のいる方向を示す三角
                    let d = sub(pos, cam.pos);
                    let v = vec2(dot(d, cam.b.r), -dot(d, cam.b.u));
                    let v = if v.length() < 1e-3 { vec2(0.0, 1.0) } else { v.normalized() };
                    let c = rect.center();
                    let k = ((inner.width() * 0.5) / v.x.abs().max(1e-3)).min((inner.height() * 0.5) / v.y.abs().max(1e-3));
                    let at = c + v * k;
                    let side = vec2(-v.y, v.x);
                    let pulse = 0.6 + 0.4 * (tf * 6.0).sin();
                    let big = if name.is_some() { 1.6 } else { 1.0 };
                    p.add(egui::Shape::convex_polygon(
                        vec![at + v * 12.0 * big, at - v * 6.0 * big + side * 9.0 * big, at - v * 6.0 * big - side * 9.0 * big],
                        hud::alpha(col, 0.8 * pulse),
                        Stroke::NONE,
                    ));
                }
            }
        }
    }

    fn draw_hud(&mut self, ctx: &Context, t: f64) {
        let mut start = false;
        let mut lobby_ui = false;
        let mut lobby = false;
        if self.mode == Mode::Versus && matches!(self.state, State::Playing | State::Over) {
            let rival = &self.rival_name;
            egui::Area::new(egui::Id::new("duel")).anchor(Align2::LEFT_TOP, vec2(16.0, 16.0)).show(ctx, |ui| {
                hud::panel(ui, "DUEL", MAGENTA, |ui| {
                    ui.set_width(220.0);
                    ui.label(RichText::new(format!("{}  -  {}", self.wins, self.losses)).color(TEXT).size(26.0).monospace());
                    ui.label(RichText::new(format!("{}  VS  {}", self.my_name, rival)).color(TEXT_DIM).small());
                    ui.label(RichText::new(format!("FIRST TO {DUEL_WIN}   ESC LEAVE")).color(AMBER).small());
                });
            });
            if self.state == State::Playing && len(self.pos) > ARENA {
                egui::Area::new(egui::Id::new("arena")).anchor(Align2::CENTER_TOP, vec2(0.0, 90.0)).show(ctx, |ui| {
                    hud::banner(ui, "COMBAT AREA LIMIT", AMBER);
                });
            }
            if self.state == State::Playing && !self.alive {
                egui::Area::new(egui::Id::new("respawn")).anchor(Align2::CENTER_CENTER, vec2(0.0, 120.0)).show(ctx, |ui| {
                    let n = (self.respawn_at - t).max(0.0).ceil();
                    ui.label(RichText::new(format!("RESPAWN IN {n:.0}")).color(AMBER).size(22.0).monospace());
                });
            }
        }
        if matches!(self.state, State::Playing | State::Over) {
            if self.mode == Mode::Solo {
            egui::Area::new(egui::Id::new("status")).anchor(Align2::LEFT_TOP, vec2(16.0, 16.0)).show(ctx, |ui| {
                hud::panel(ui, "STATUS", CYAN, |ui| {
                    ui.set_width(200.0);
                    ui.label(RichText::new(format!("{:08}", self.score)).color(TEXT).size(26.0).monospace());
                    ui.label(RichText::new(format!("HI {:08}", self.hi.max(self.score))).color(TEXT_DIM).small());
                    ui.label(RichText::new(format!("WAVE {:02}   HOSTILES {}", self.wave, self.enemies.len())).color(AMBER).small());
                });
            });
            }
            egui::Area::new(egui::Id::new("hull")).anchor(Align2::RIGHT_TOP, vec2(-16.0, 16.0)).show(ctx, |ui| {
                hud::panel(ui, "HULL", if self.hull <= 2 { MAGENTA } else { GREEN }, |ui| {
                    ui.horizontal(|ui| {
                        for i in 0..5 {
                            let on = i < self.hull;
                            hud::status_lamp(ui, if on { GREEN } else { CYAN_DIM }, on && self.hull <= 2, t);
                        }
                    });
                    ui.label(RichText::new(format!("SPEED {:>4.0}", self.speed * 10.0)).color(TEXT_DIM).small());
                });
            });
            egui::Area::new(egui::Id::new("radar")).anchor(Align2::LEFT_BOTTOM, vec2(16.0, -16.0)).show(ctx, |ui| {
                // 上が機首の方向。距離 80 までを映す
                let mut pts: Vec<(V3, bool)> = self.enemies.iter().map(|e| (e.pos, e.kind == Kind::Hauler)).collect();
                if let Some(r) = self.rival.as_ref().filter(|r| r.alive) {
                    pts.push((r.pos_at(t), true));
                }
                let blips: Vec<hud::Blip> = pts
                    .iter()
                    .map(|(pos, sel)| {
                        let d = sub(*pos, self.pos);
                        let (x, z) = (dot(d, self.basis.r), dot(d, self.basis.f));
                        hud::Blip { angle: (-z).atan2(x), dist: (len(d) / 80.0).min(1.0), selected: *sel, lost: false, vanish: None }
                    })
                    .collect();
                self.radar_center = hud::radar(ui, 170.0, t, false, &blips).rect.center();
            });
        }
        match self.state {
            State::Title => {
                egui::Area::new(egui::Id::new("title")).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
                    ui.vertical_centered(|ui| {
                        let tf = t as f32;
                        for (dx, c) in [(-3.0, MAGENTA), (3.0, CYAN), (0.0, Color32::WHITE)] {
                            let shift = if (tf * 3.0).fract() < 0.1 { dx * 2.0 } else { dx * 0.3 };
                            ui.painter().text(
                                ui.max_rect().center_top() + vec2(shift, 40.0),
                                Align2::CENTER_CENTER,
                                "HORIZON BREAKER",
                                FontId::monospace(64.0),
                                hud::alpha(c, if c == Color32::WHITE { 1.0 } else { 0.6 }),
                            );
                        }
                        ui.add_space(90.0);
                        ui.label(RichText::new("FREE-FLIGHT SPACE COMBAT").color(TEXT_DIM));
                        ui.add_space(30.0);
                        if hud::hype_button(ui, "LAUNCH", t).clicked() {
                            start = true;
                        }
                        ui.add_space(14.0);
                        if hud::button(ui, "VERSUS  -  LAN", MAGENTA, true).clicked() {
                            lobby = true;
                        }
                        ui.add_space(26.0);
                        ui.label(RichText::new("W/S PITCH   A/D YAW   Q/E ROLL   SHIFT BOOST   SPACE FIRE").color(TEXT_DIM).monospace());
                        ui.label(RichText::new("ENTER SOLO   V VERSUS").color(AMBER).monospace());
                    });
                });
            }
            State::Lobby => lobby_ui = true,
            State::Over if t - self.over_at > 3.0 && self.mode == Mode::Versus => {
                egui::Area::new(egui::Id::new("over")).anchor(Align2::CENTER_CENTER, vec2(0.0, 80.0)).show(ctx, |ui| {
                    let col = if self.duel_note == "VICTORY" { GREEN } else { MAGENTA };
                    hud::panel(ui, "DUEL REPORT", col, |ui| {
                        ui.set_width(320.0);
                        ui.label(RichText::new(&self.duel_note).color(col).size(22.0).monospace());
                        ui.label(RichText::new(format!("KILLS  {}", self.wins)).color(TEXT).monospace());
                        ui.label(RichText::new(format!("LOSSES {}", self.losses)).color(TEXT_DIM).monospace());
                        ui.add_space(40.0);
                        ui.vertical_centered(|ui| {
                            if hud::hype_button(ui, "LOBBY", t).clicked() {
                                lobby = true;
                            }
                            ui.add_space(20.0);
                        });
                    });
                });
            }
            State::Over if t - self.over_at > 3.0 => {
                egui::Area::new(egui::Id::new("over")).anchor(Align2::CENTER_CENTER, vec2(0.0, 80.0)).show(ctx, |ui| {
                    hud::panel(ui, "MISSION REPORT", MAGENTA, |ui| {
                        ui.set_width(320.0);
                        ui.label(RichText::new(format!("SCORE  {:08}", self.score)).color(TEXT).size(20.0).monospace());
                        ui.label(RichText::new(format!("HI     {:08}", self.hi)).color(TEXT_DIM).monospace());
                        ui.label(RichText::new(format!("WAVE   {:02}", self.wave)).color(TEXT_DIM).monospace());
                        ui.add_space(14.0);
                        ui.vertical_centered(|ui| {
                            if hud::hype_button(ui, "RELAUNCH", t).clicked() {
                                start = true;
                            }
                            ui.add_space(20.0);
                        });
                    });
                });
            }
            _ => {}
        }
        if start {
            self.start(t);
        }
        if lobby {
            self.enter_lobby(t);
        }
        if lobby_ui {
            self.lobby_ui(ctx, t);
        }
    }

    /// 対戦相手を呼ぶ画面
    fn lobby_ui(&mut self, ctx: &Context, t: f64) {
        enum Act {
            Call,
            Cancel,
            Accept,
            Decline,
            Back,
        }
        let mut act = None;
        let host = net::hostname();
        let me = match self.net.as_ref().map(|n| n.port) {
            Some(p) if p != net::PORT => format!("{host}:{p}"),
            _ => host,
        };
        egui::Area::new(egui::Id::new("lobby")).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
            hud::panel(ui, "VERSUS LINK", MAGENTA, |ui| {
                ui.set_width(540.0);
                ui.horizontal(|ui| {
                    let calling = self.challenge.as_ref().is_some_and(|c| !c.addrs.is_empty());
                    let blips: Vec<hud::Blip> = if calling || self.offer.is_some() {
                        vec![hud::Blip { angle: -0.9, dist: 0.7, selected: true, lost: false, vanish: None }]
                    } else {
                        Vec::new()
                    };
                    hud::radar(ui, 150.0, t, self.challenge.is_some(), &blips);
                    ui.add_space(12.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(format!("CALLSIGN  {}", self.my_name)).color(TEXT).monospace());
                        ui.label(RichText::new("YOUR HOSTNAME  (TELL YOUR RIVAL)").color(TEXT_DIM).small());
                        ui.label(RichText::new(&me).color(GREEN).size(18.0).monospace());
                        if !self.net_err.is_empty() {
                            ui.label(RichText::new(format!("NETWORK ERROR: {}", self.net_err)).color(MAGENTA).small());
                        }
                    });
                });
                ui.add_space(12.0);
                if let Some(o) = &self.offer {
                    hud::panel(ui, "INCOMING CHALLENGE", AMBER, |ui| {
                        ui.set_width(510.0);
                        ui.vertical_centered(|ui| {
                            let who = format!("{} ({})", o.name, o.addr.ip());
                            ui.label(RichText::new(format!("{who} WANTS TO DUEL")).color(TEXT).size(18.0).monospace());
                            ui.add_space(44.0);
                            if hud::hype_button(ui, "ACCEPT", t).clicked() {
                                act = Some(Act::Accept);
                            }
                            ui.add_space(44.0);
                            if hud::button(ui, "DECLINE", TEXT_DIM, true).clicked() {
                                act = Some(Act::Decline);
                            }
                        });
                    });
                    ui.add_space(8.0);
                }
                ui.label(RichText::new("RIVAL HOSTNAME").color(TEXT_DIM).small());
                ui.horizontal(|ui| {
                    let busy = self.challenge.is_some();
                    let edit = ui.add_enabled(
                        !busy,
                        egui::TextEdit::singleline(&mut self.target_input).hint_text("e.g. my-laptop").desired_width(300.0).font(FontId::monospace(16.0)),
                    );
                    if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !busy {
                        act = Some(Act::Call);
                    }
                    if busy {
                        if hud::button(ui, "CANCEL", TEXT_DIM, true).clicked() {
                            act = Some(Act::Cancel);
                        }
                    } else if hud::button(ui, "CALL", MAGENTA, !self.target_input.trim().is_empty()).clicked() && !self.target_input.trim().is_empty() {
                        act = Some(Act::Call);
                    }
                });
                let dots = ".".repeat(1 + (t * 2.0) as usize % 3);
                if let Some(c) = &self.challenge {
                    let line = if c.addrs.is_empty() {
                        format!("LOOKING UP {}.local{dots}", c.target.trim_end_matches(".local"))
                    } else {
                        format!("CALLING {} ({}){dots}", c.target, c.addrs[0].ip())
                    };
                    ui.label(RichText::new(line).color(AMBER).monospace());
                } else if !self.lobby_note.is_empty() {
                    ui.label(RichText::new(&self.lobby_note).color(MAGENTA).monospace());
                } else {
                    ui.label(RichText::new("ENTER THE RIVAL'S HOSTNAME, OR WAIT FOR A CALL").color(TEXT_DIM).small());
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if hud::button(ui, "BACK", TEXT_DIM, true).clicked() {
                        act = Some(Act::Back);
                    }
                    ui.label(RichText::new("ESC BACK").color(TEXT_DIM).small());
                });
            });
        });
        match act {
            Some(Act::Call) => self.call(t),
            Some(Act::Cancel) => self.cancel_call(),
            Some(Act::Accept) => self.accept(t),
            Some(Act::Decline) => self.decline(t),
            Some(Act::Back) => {
                self.net = None;
                self.challenge = None;
                self.state = State::Title;
            }
            None => {}
        }
    }
}

impl eframe::App for Game {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        let t = ctx.input(|i| i.time);
        let dt = ctx.input(|i| i.stable_dt).clamp(0.001, 0.05);
        self.update(ctx, t, dt);
        egui::CentralPanel::default().frame(egui::Frame::new()).show(ctx, |ui| {
            let rect = ui.max_rect();
            let p = ui.painter_at(rect);
            self.draw_world(&p, rect, t);
        });
        self.draw_hud(ctx, t);
        self.fx.retain(|(k, s)| ((t - s) as f32) < k.duration());
        let list: Vec<(fx::Kind, f32)> = self.fx.iter().map(|(k, s)| (*k, (t - s) as f32)).collect();
        let center = ctx.content_rect().center();
        fx::draw_all(ctx, &list, t, &fx::Anchors { origin: self.radar_center, target: center, texts: &self.texts });
        dev_screenshot(ctx, t);
        ctx.request_repaint();
    }
}

/// 画面確認用: HB_SHOT=<path.ppm> で、HB_SHOT_AFTER 秒（既定 4）後に画面を保存して終了する。
fn dev_screenshot(ctx: &Context, t: f64) {
    let Ok(path) = std::env::var("HB_SHOT") else { return };
    let delay: f64 = std::env::var("HB_SHOT_AFTER").ok().and_then(|s| s.parse().ok()).unwrap_or(4.0);
    let id = egui::Id::new("shot");
    if t > delay && !ctx.data_mut(|d| *d.get_temp_mut_or(id, false)) {
        ctx.data_mut(|d| d.insert_temp(id, true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
    }
    let image = ctx.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::Screenshot { image, .. } => Some(image.clone()),
            _ => None,
        })
    });
    if let Some(img) = image {
        let mut out = format!("P6\n{} {}\n255\n", img.size[0], img.size[1]).into_bytes();
        for p in &img.pixels {
            out.extend_from_slice(&[p.r(), p.g(), p.b()]);
        }
        let _ = std::fs::write(&path, out);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}
