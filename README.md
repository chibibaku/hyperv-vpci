# VirtualPCI

Hyper-V VM に PCIe エンドポイントを接続するツール

## 動作要件

- Windows 11 (build 26300)
- Hyper-V
- Visual Studio C++ Build Tools（ビルド用）

## 使い方

### ビルド

```powershell
.\dist\build.ps1
```

### 実行

- CLI :
    ```
    .\dist\vpci.exe profiles
    .\dist\vpci.exe check template
    .\dist\vpci.exe list
    ```
- GUI :
    ```
    .\dist\vpci-gui.exe
    ```

### アタッチ

- CLI : `.\dist\vpci.exe attach "VM名" template --log`
- GUI : 起動中のVMとプロファイルを選び、`Attach`
  - F5 で一覧を更新できます。

### デタッチ

- CLI : Ctrl+C
- GUI : `Detach`
  - デタッチ前にゲストのシャットダウンを行うこと
  - （VM 稼働中のデタッチと再アタッチはサポート対象外）

### その他

- `--log` で通信ログを表示
  - `VPCI_LOG_PATH` を指定するとファイルに出力

## プロファイル

実行ファイルと同じフォルダの `profiles/<フォルダ名>/device.toml` から読み込みます。

[テンプレート](dist/profiles/template/device.toml)をコピーして追加できます。フォルダ名は英数字で始め、英数字、ハイフン、アンダースコアを使えます。

| 項目                                 | 内容                                                        |
| ----------------------------------- | ----------------------------------------------------------- |
| `name`                              | 表示名                                                       |
| `backend`                           | カスタム実装 ID（CLI と GUI では省略）                         |
| `[pci]`                             | PCI ID、Class、Revision、Command マスク、Capability オフセット |
| `[[bars]]`                          | BAR 番号、種類、容量、Prefetch、初期アドレス                    |
| `[[config]]` / `[[bars.registers]]` | DWORD のオフセット、初期値、書き込みマスク                      |
| `[mailbox]`                         | 対象 BAR、送信領域、Submit、Status、エコー領域                  |

- BAR 容量は 16 バイト以上の 2 の累乗
- バッファ BAR は最大 64 MiB、64-bit BAR は 2 スロットを使用
- 未定義の Config Space は 0 を返し、バッファ BAR の未定義領域は読み書き可能
- レジスタの書き込みマスクを省略するとゲストからは読み取り専用
- I/O ポート BAR と MSI-X は未対応

## Rust API

Rust から `vpci-core` を直接利用：

1. `initialize_com_security()` を呼び、ガードを保持
2. `Profile::from_toml` または `ProfileDirectory::load` でプロファイルを読み込み
3. `Session::attach` または `Session::attach_by_name` で接続
4. `Session::read_bar` / `write_bar` でバッファ BAR にアクセス

- ホストからの書き込みにはゲスト向けマスクを適用しない
- 独自の動作には `Backend` と `Endpoint` を実装し、TOML の `backend` と同じ ID を返すインスタンスを渡す
- `DeviceIo` でゲスト RAM、`Interrupt` で MSI を操作

## EFI によるゲスト検証

Hyper-V が有効な Windows の管理者 PowerShell で実行します。EFI のビルドには Visual Studio C++ Build Tools が必要です。

### セットアップ

検証用 VM と起動可能な VHDX を作成：

```powershell
.\test\efi\setup.ps1
```

- 同名 VM または出力先がある場合は変更せずに停止
- 既存の検証用 VM を使う場合は自動チェックポイントを無効にし、チェックポイントを残さないこと

### 検証

- Release :
    ```powershell
    .\dist\build.ps1
    .\test\efi\verify.ps1 -Profile template
    ```
- Debug :
    ```powershell
    .\dist\build.ps1 -DebugBuild
    .\test\efi\verify.ps1 -Profile template -DebugBuild
    ```

- vGPU の検証には `-Profile vgpu-test -HostExe <vgpu-host.exe のパス>` を指定
- 一時 VHDX から起動し、終了時に元のディスクと起動順序に復元
- ゲストの結果とホストの標準出力・標準エラーは構成ごとに `test/<プロファイル>.<debug|release>.RESULT.TXT`、`.host.log`、`.host.err.log` に出力

## クレジット

- [jlagedo/hyperv-virtiofs](https://github.com/jlagedo/hyperv-virtiofs/) under MIT License

## ライセンス

MIT