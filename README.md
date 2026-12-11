# HORIZON BREAKER

[sf-hud](https://github.com/nishida-hiroki/sf-hud) を使った、3D 空間を自由に飛び回るワイヤーフレームのシューティング。
撃墜した敵はブラックホールに吸い込まれ、一点に潰れてから爆発する。

![プレイ画面](docs/play.gif)

## どんなゲーム

宇宙空間を機首の向きで自由に飛び、波状に来る敵機（マゼンタ）を撃ち落とす。
左下のレーダーで敵の方向をつかみ、照準の枠に入れて撃つ。被弾すると右上の HULL が減り、なくなるとゲームオーバー。
ウェーブを越えるごとに敵が増える。

| 交戦 | 撃墜：ブラックホール | 爆発 |
| --- | --- | --- |
| ![交戦](docs/combat.png) | ![ブラックホール](docs/blackhole.png) | ![爆発](docs/explosion.png) |

遠くの敵を落とすと、小さなブラックホールが潰れたあと、光芒が画面いっぱいに広がる。

| 遠距離で撃墜 | 遠距離の爆発 |
| --- | --- |
| ![遠距離で撃墜](docs/far-kill.gif) | ![遠距離の爆発](docs/far-kill.png) |

LAN 内の相手とホスト名を指定して 1 対 1 の対戦もできる（[対戦](#対戦versus)）。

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

## 見本画像の撮り方

`docs/` の画像はゲームを自動操縦させて撮っている（Linux なら X11 で動かすと確実）。`HB_SEED` を付けると毎回同じ展開になる。

```
# 0〜20 秒を 15 fps で rec/00001.ppm から保存して終了（play.gif は HB_SEED=61 の 1.1〜6 秒）
HB_AUTOPLAY=1 HB_SEED=61 HB_REC=rec HB_REC_FPS=15 HB_REC_TO=20 cargo run --release

# 前方の遠くに遅い敵を出して、遠距離で撃ち落とす（far-kill の撮影用）
HB_AUTOPLAY=1 HB_AUTOPLAY_FAR=1 HB_REC=rec HB_REC_FPS=15 HB_REC_TO=10 cargo run --release

# 4 秒後の画面を 1 枚保存して終了
HB_AUTOPLAY=1 HB_SHOT=shot.ppm cargo run --release
```

## ライセンス

MIT または Apache-2.0 のどちらか好きな方。
