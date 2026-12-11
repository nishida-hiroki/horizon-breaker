# HORIZON BREAKER

[sf-hud](https://github.com/nishida-hiroki/sf-hud) を使った、3D 空間を自由に飛び回るワイヤーフレームのシューティング。
撃墜した敵はブラックホールに吸い込まれ、一点に潰れてから爆発する。

## 遊ぶ

[Releases](https://github.com/nishida-hiroki/horizon-breaker/releases) から OS に合ったファイルを落として、中の実行ファイルを起動する。

- Linux: `horizon-breaker-<版>-x86_64-unknown-linux-gnu.tar.gz`
- Windows: `horizon-breaker-<版>-x86_64-pc-windows-msvc.zip`

ソースから動かすなら `cargo run --release`。

## 操作

| キー | 動作 |
| --- | --- |
| W / S（↑ / ↓） | 機首の上げ下げ |
| A / D（← / →） | 旋回 |
| Q / E | 傾け |
| Shift | 加速 |
| Space / 左クリック | 射撃 |
| Enter | ひとりで出撃 |
| V | 対戦（VERSUS） |
| Esc | 対戦をやめる |

## 対戦（VERSUS）

1. タイトルで V を押すと、自分のホスト名が表示される。それを相手に伝える。
2. 相手のホスト名を入れて CALL。`名前.local` を mDNS で引いて申し込む（IP アドレスや `名前:ポート` も可）。
3. 相手が ACCEPT すると 1 対 1 のドッグファイト。先に 5 機落とした方の勝ち。

- 通信は UDP 47800 番。ファイアウォールで開けておく。
- ホスト名で引くには、相手のマシンで mDNS（Linux は avahi、Windows・macOS は標準）が動いている必要がある。
- 表示名はホスト名。環境変数 `HB_NAME` で変えられる。

## リリースの作り方

`v` で始まるタグを push すると、GitHub Actions が Linux と Windows の実行ファイルをビルドしてリリースに置く。

```
git tag v0.1.0
git push origin v0.1.0
```

## ライセンス

MIT または Apache-2.0 のどちらか好きな方。
