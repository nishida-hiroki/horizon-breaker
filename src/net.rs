//! LAN 対戦の通信。
//!
//! - 相手探し: 入力されたホスト名だけを mDNS で引く（`名前.local`）。ネットワーク上の
//!   全員を探し回ったり、こちらから何かを名乗ったりはしない（名乗るのは OS の役目）
//! - 対戦中: UDP で機体の状態・射撃・命中・撃墜をやりとりする
//!
//! 状態と射撃は落ちても次で取り戻せるので送りっぱなし。命中・撃墜・承諾など
//! 落ちると食い違うものは、相手から受け取り通知（Ack）が来るまで送り直す。

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::mpsc;

use mdns_sd::{HostnameResolutionEvent, Receiver, ServiceDaemon};

/// 対戦に使う UDP ポート。埋まっていたら空いているポートを使う
pub const PORT: u16 = 47800;
const MAGIC: [u8; 4] = *b"HBR1";
/// 受け取り通知が来ないとき送り直す間隔と、あきらめるまでの秒
const RESEND: f64 = 0.15;
const GIVE_UP: f64 = 6.0;
/// ホスト名を引くのを待つ秒
const LOOKUP_MS: u64 = 3000;

pub type V3 = [f32; 3];

#[derive(Clone, Debug)]
pub enum Msg {
    /// 対戦の申し込み
    Invite { name: String },
    Accept { name: String },
    Decline,
    Leave,
    /// 自機の状態（毎秒 30 回）
    State { pos: V3, r: V3, u: V3, speed: f32, alive: bool, invuln: bool },
    /// 射撃。弾は撃った機体に固定した座標で飛ぶので、機体から見た位置と速度で送る
    Shot { id: u32, lp: V3, lv: V3 },
    /// 撃った側が当たったと判定した弾
    Hit { id: u32 },
    /// 撃墜された（送り主がやられた）
    Dead { pos: V3, r: V3, u: V3 },
    Ack { seq: u32 },
}

/// 受け取ったもの
pub struct Incoming {
    pub from: u64,
    pub addr: SocketAddr,
    pub match_id: u32,
    pub msg: Msg,
}

/// ホスト名を引いた結果
pub enum Lookup {
    Pending,
    Found(Vec<SocketAddr>),
    Failed(String),
}

/// 引いている途中のもの
enum Resolving {
    Mdns { host: String, port: u16, rx: Receiver<HostnameResolutionEvent> },
    System(mpsc::Receiver<Result<Vec<SocketAddr>, String>>),
}

struct Pending {
    seq: u32,
    to: SocketAddr,
    bytes: Vec<u8>,
    first: f64,
    last: f64,
}

pub struct Net {
    sock: UdpSocket,
    pub id: u64,
    pub port: u16,
    /// ホスト名を引くときだけ作る（引くだけで、何も名乗らない）
    daemon: Option<ServiceDaemon>,
    resolving: Option<Resolving>,
    seq: u32,
    pending: Vec<Pending>,
    seen: HashSet<(u64, u32)>,
}

impl Net {
    pub fn start(id: u64) -> Result<Self, String> {
        let sock = UdpSocket::bind(("0.0.0.0", PORT)).or_else(|_| UdpSocket::bind(("0.0.0.0", 0))).map_err(|e| format!("UDP: {e}"))?;
        sock.set_nonblocking(true).map_err(|e| e.to_string())?;
        let port = sock.local_addr().map_err(|e| e.to_string())?.port();
        Ok(Self { sock, id, port, daemon: None, resolving: None, seq: 0, pending: Vec::new(), seen: HashSet::new() })
    }

    /// 相手を引きはじめる。`名前`、`名前.local`、IP アドレス、末尾に `:ポート` も書ける
    pub fn lookup(&mut self, target: &str) -> Lookup {
        self.cancel_lookup();
        let target = target.trim();
        let (host, port) = match target.rsplit_once(':') {
            Some((h, p)) if p.parse::<u16>().is_ok() => (h.trim(), p.parse().unwrap()),
            _ => (target, PORT),
        };
        if host.is_empty() {
            return Lookup::Failed("ENTER A HOSTNAME".into());
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Lookup::Found(vec![SocketAddr::new(ip, port)]);
        }
        let bare = host.trim_end_matches('.');
        if !bare.contains('.') || bare.to_ascii_lowercase().ends_with(".local") {
            // LAN の名前: mDNS で引く
            let name = if bare.contains('.') { format!("{bare}.") } else { format!("{bare}.local.") };
            if self.daemon.is_none() {
                match ServiceDaemon::new() {
                    Ok(d) => self.daemon = Some(d),
                    Err(e) => return Lookup::Failed(format!("mDNS: {e}")),
                }
            }
            match self.daemon.as_ref().unwrap().resolve_hostname(&name, Some(LOOKUP_MS)) {
                Ok(rx) => self.resolving = Some(Resolving::Mdns { host: name, port, rx }),
                Err(e) => return Lookup::Failed(format!("mDNS: {e}")),
            }
        } else {
            // ふつうの DNS 名: 待たされることがあるので別スレッドで引く
            let (tx, rx) = mpsc::channel();
            let q = (host.to_string(), port);
            std::thread::spawn(move || {
                let r = q.to_socket_addrs().map(|a| a.filter(|a| a.is_ipv4()).collect::<Vec<_>>()).map_err(|e| e.to_string());
                let _ = tx.send(r);
            });
            self.resolving = Some(Resolving::System(rx));
        }
        Lookup::Pending
    }

    pub fn cancel_lookup(&mut self) {
        if let (Some(Resolving::Mdns { host, .. }), Some(d)) = (self.resolving.take(), &self.daemon) {
            let _ = d.stop_resolve_hostname(&host);
        }
    }

    /// 引いている途中なら結果を見る（終わっていなければ Pending、何も引いていなければ None）
    pub fn poll_lookup(&mut self) -> Option<Lookup> {
        let r = match self.resolving.as_ref()? {
            Resolving::Mdns { port, rx, .. } => {
                let mut r = Lookup::Pending;
                while let Ok(ev) = rx.try_recv() {
                    match ev {
                        HostnameResolutionEvent::AddressesFound(_, ips) => {
                            let mut addrs: Vec<SocketAddr> =
                                ips.iter().map(|ip| ip.to_ip_addr()).filter(IpAddr::is_ipv4).map(|ip| SocketAddr::new(ip, *port)).collect();
                            addrs.sort_by_key(|a| (a.ip().is_loopback(), a.ip().to_string()));
                            if !addrs.is_empty() {
                                r = Lookup::Found(addrs);
                            }
                        }
                        HostnameResolutionEvent::SearchTimeout(_) => r = Lookup::Failed("HOST NOT FOUND".into()),
                        _ => {}
                    }
                }
                r
            }
            Resolving::System(rx) => match rx.try_recv() {
                Ok(Ok(a)) if !a.is_empty() => Lookup::Found(a),
                Ok(_) => Lookup::Failed("HOST NOT FOUND".into()),
                Err(mpsc::TryRecvError::Empty) => Lookup::Pending,
                Err(_) => Lookup::Failed("HOST NOT FOUND".into()),
            },
        };
        if !matches!(r, Lookup::Pending) {
            self.cancel_lookup();
        }
        Some(r)
    }

    pub fn send(&mut self, to: SocketAddr, match_id: u32, msg: &Msg, reliable: bool, now: f64) {
        let seq = if reliable {
            self.seq += 1;
            self.seq
        } else {
            0
        };
        let bytes = encode(self.id, match_id, seq, msg);
        let _ = self.sock.send_to(&bytes, to);
        if reliable {
            self.pending.push(Pending { seq, to, bytes, first: now, last: now });
        }
    }

    /// 届いたパケットを処理する。毎フレーム呼ぶ
    pub fn poll(&mut self, now: f64) -> Vec<Incoming> {
        let mut out = Vec::new();
        let mut buf = [0u8; 1500];
        while let Ok((n, addr)) = self.sock.recv_from(&mut buf) {
            let Some((from, match_id, seq, msg)) = decode(&buf[..n]) else { continue };
            if from == self.id {
                continue;
            }
            if let Msg::Ack { seq } = msg {
                self.pending.retain(|p| !(p.seq == seq && p.to == addr));
                continue;
            }
            if seq != 0 {
                let ack = encode(self.id, match_id, 0, &Msg::Ack { seq });
                let _ = self.sock.send_to(&ack, addr);
                if !self.seen.insert((from, seq)) {
                    continue; // 送り直しで二度目に届いたもの
                }
            }
            out.push(Incoming { from, addr, match_id, msg });
        }

        // 受け取り通知の来ないものを送り直す
        self.pending.retain(|p| now - p.first < GIVE_UP);
        for p in &mut self.pending {
            if now - p.last > RESEND {
                p.last = now;
                let _ = self.sock.send_to(&p.bytes, p.to);
            }
        }
        out
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        self.cancel_lookup();
        if let Some(d) = &self.daemon {
            let _ = d.shutdown();
        }
    }
}

/// このマシンのホスト名（相手に入力してもらう名前）
pub fn hostname() -> String {
    let h = std::fs::read_to_string("/proc/sys/kernel/hostname").or_else(|_| std::env::var("COMPUTERNAME")).unwrap_or_default();
    let h = h.trim();
    if h.is_empty() { "localhost".into() } else { h.into() }
}

/// 画面に出す自分の名前。HB_NAME があればそれ、なければホスト名
pub fn default_name() -> String {
    let n = std::env::var("HB_NAME").unwrap_or_else(|_| hostname());
    let n: String = n.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(16).collect();
    if n.is_empty() { "PILOT".into() } else { n.to_uppercase() }
}

// ---- バイト列 ------------------------------------------------------------------

fn encode(from: u64, match_id: u32, seq: u32, msg: &Msg) -> Vec<u8> {
    let mut w = Vec::with_capacity(64);
    w.extend_from_slice(&MAGIC);
    w.extend_from_slice(&from.to_le_bytes());
    w.extend_from_slice(&match_id.to_le_bytes());
    w.extend_from_slice(&seq.to_le_bytes());
    let v3 = |w: &mut Vec<u8>, v: &V3| v.iter().for_each(|x| w.extend_from_slice(&x.to_le_bytes()));
    let s = |w: &mut Vec<u8>, s: &str| {
        let b = &s.as_bytes()[..s.len().min(64)];
        w.push(b.len() as u8);
        w.extend_from_slice(b);
    };
    match msg {
        Msg::Invite { name } => {
            w.push(1);
            s(&mut w, name);
        }
        Msg::Accept { name } => {
            w.push(2);
            s(&mut w, name);
        }
        Msg::Decline => w.push(3),
        Msg::Leave => w.push(4),
        Msg::State { pos, r, u, speed, alive, invuln } => {
            w.push(5);
            v3(&mut w, pos);
            v3(&mut w, r);
            v3(&mut w, u);
            w.extend_from_slice(&speed.to_le_bytes());
            w.push(*alive as u8 | (*invuln as u8) << 1);
        }
        Msg::Shot { id, lp, lv } => {
            w.push(6);
            w.extend_from_slice(&id.to_le_bytes());
            v3(&mut w, lp);
            v3(&mut w, lv);
        }
        Msg::Hit { id } => {
            w.push(7);
            w.extend_from_slice(&id.to_le_bytes());
        }
        Msg::Dead { pos, r, u } => {
            w.push(8);
            v3(&mut w, pos);
            v3(&mut w, r);
            v3(&mut w, u);
        }
        Msg::Ack { seq } => {
            w.push(9);
            w.extend_from_slice(&seq.to_le_bytes());
        }
    }
    w
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (a, b) = self.0.split_first_chunk::<N>()?;
        self.0 = b;
        Some(*a)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
    fn f32(&mut self) -> Option<f32> {
        self.take().map(f32::from_le_bytes).filter(|x| x.is_finite())
    }
    fn v3(&mut self) -> Option<V3> {
        Some([self.f32()?, self.f32()?, self.f32()?])
    }
    fn str(&mut self) -> Option<String> {
        let n = self.u8()? as usize;
        let s = self.0.get(..n)?;
        self.0 = &self.0[n..];
        Some(String::from_utf8_lossy(s).into_owned())
    }
}

fn decode(b: &[u8]) -> Option<(u64, u32, u32, Msg)> {
    let mut r = Reader(b);
    if r.take::<4>()? != MAGIC {
        return None;
    }
    let from = u64::from_le_bytes(r.take()?);
    let match_id = r.u32()?;
    let seq = r.u32()?;
    let msg = match r.u8()? {
        1 => Msg::Invite { name: r.str()? },
        2 => Msg::Accept { name: r.str()? },
        3 => Msg::Decline,
        4 => Msg::Leave,
        5 => {
            let (pos, rr, u, speed, flags) = (r.v3()?, r.v3()?, r.v3()?, r.f32()?, r.u8()?);
            Msg::State { pos, r: rr, u, speed, alive: flags & 1 != 0, invuln: flags & 2 != 0 }
        }
        6 => Msg::Shot { id: r.u32()?, lp: r.v3()?, lv: r.v3()? },
        7 => Msg::Hit { id: r.u32()? },
        8 => Msg::Dead { pos: r.v3()?, r: r.v3()?, u: r.v3()? },
        9 => Msg::Ack { seq: r.u32()? },
        _ => return None,
    };
    Some((from, match_id, seq, msg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let msgs = [
            Msg::Invite { name: "ACE".into() },
            Msg::State { pos: [1.0, 2.0, 3.0], r: [1.0, 0.0, 0.0], u: [0.0, 1.0, 0.0], speed: 11.0, alive: true, invuln: false },
            Msg::Shot { id: 7, lp: [0.3, 0.0, 1.0], lv: [0.0, 0.0, 70.0] },
            Msg::Dead { pos: [0.0; 3], r: [1.0, 0.0, 0.0], u: [0.0, 1.0, 0.0] },
        ];
        for m in msgs {
            let b = encode(42, 9, 3, &m);
            let (from, mid, seq, back) = decode(&b).unwrap();
            assert_eq!((from, mid, seq), (42, 9, 3));
            assert_eq!(format!("{m:?}"), format!("{back:?}"));
        }
        assert!(decode(b"junk").is_none());
    }
}
