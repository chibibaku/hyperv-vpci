# core/vendor の上流差分

比較元は `jlagedo/hyperv-virtiofs` の [`ea71dd781e58d637c62a3facbbac5bd82b7b09c5`](https://github.com/jlagedo/hyperv-virtiofs/tree/ea71dd781e58d637c62a3facbbac5bd82b7b09c5) です。2026-11-27 に取得した `main` と、現在の `crates/core/vendor` を比較しました。初回取り込み時の上流 SHA は [NOTICE.md](NOTICE.md) に記録されていません。

行数は上流からローカルへの追加・削除で、合計 **+320 / -1041 行**です。上流にのみあるファイルは全行を削除として数えています。

| ファイル | 差分 | 残っている変更 |
| --- | ---: | --- |
| `hcs-sys/Cargo.toml` | +3 / -11 | 単体で使えるパッケージ定義。 |
| `hdv-sys/Cargo.toml` | +3 / -11 | 単体で使えるパッケージ定義。 |
| `hdv/Cargo.toml` | +3 / -11 | 単体で使えるパッケージ定義と、同梱した `hdv-sys` へのパス依存。 |
| `hcs-sys/src/lib.rs` | +8 / -114 | `computecore.dll` と `kernel32.dll` を直接インポートし、`HcsEnumerateComputeSystems` を追加。対象は既存 VM の列挙・オープンと結果取得に必要な API。上流の VM 作成・起動・設定変更・終了・プロパティ取得と非 Windows スタブは省略。 |
| `hdv-sys/src/lib.rs` | +2 / -187 | `vmdevicehost.dll` を直接インポート。外部ホスト登録、PCI、ゲストメモリ、MSI の ABI に限定。上流のインプロセス用初期化、拡張初期化、ドアベル、非 Windows スタブは省略。 |
| `hdv/src/lib.rs` | +17 / -298 | 外部ホストの初期化と解放を担当する小さなラッパー。上流の汎用 `Device`・`Aperture`・共有ホスト向けラッパーは省略し、vPCI のゲスト I/O は `pci.rs` が担当。 |
| `hdv/src/pci.rs` | +280 / -168 | PCI 構成空間と BAR アクセスの検証、BAR コールバックへの `GuestMemory` 引き渡し、`DeviceIo` によるゲストメモリ操作・MSI・ハンドルの無効化を追加。外部ホストで直接書き込みが拒否されたときは書き込み可能な aperture を使い、一時 aperture 経由のコピーは Windows のプロセスメモリ API で行う。生成 API は単一ホスト・単一デバイス用。上流の virtio-fs 固有 ID、共有ホスト API、付属 GUID テストは省略。 |
| `hdv/src/proxy.rs` | +4 / -24 | モジュール説明を VM worker 経由の接続に合わせ、PID・IPC セクションの記録とそのアクセサーを省略。登録実行の有無と HRESULT は保持。 |
| `hdv/src/vmworker.rs` | +0 / -217 | 上流の付属モジュールは省略。VMMS での接続処理は `crates/core/src/worker.rs` が担当。 |
