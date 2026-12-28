# Getting started

[日本語](#はじめに)

> There is no release yet. This describes how the first one will be used.

## What you need

- A computer with Windows 11.
- A Nintendo Switch that runs [Atmosphère](https://github.com/Atmosphere-NX/Atmosphere), in the same local network as the computer.
- Its SD card in the computer once, to pair them.

NX Bridge has been tried on the first model of the Switch with system version 23.6.0, Atmosphère 1.12.3 and a FAT32 card. Others may work, but have not been tried.

## Installing

1. **Computer:** run `nx-bridge-setup.exe`. It installs NX Bridge for you only. Administrator rights are needed just for WinFsp, which shows the drive.
2. **Console:** turn it off and put its SD card into the computer. Copy the folder `atmosphere` from the Switch package to the card. Folders with the same name are merged, and nothing else has to be replaced.
3. **Pairing:** in the window of NX Bridge, choose the SD card under *Add a console* and select **Pair**.
4. Eject the card, put it back into the console and turn the console on.

The SD card then appears as a drive in the Explorer whenever the console is on and in the same network. The icon in the notification area shows whether it is connected.

The installer is not signed. Windows therefore warns about it, and computers with Smart App Control refuse to run it. Get it only from the [releases of this project](https://github.com/0xmorarin/NX-Bridge/releases), and compare its SHA-256 with the one given there.

## What you can do

- Look at and copy the files on the SD card. The drive is read-only: nothing on the card can be changed or deleted with it.
- Give each console a name. Several consoles can be connected at the same time.

The console is not reachable while it sleeps. The drive comes back by itself afterwards.

## Updating

- **Computer:** run the new installer. Settings and pairings stay.
- **Console:** turn it off and copy the folder `atmosphere` from the new package to the SD card. It stays paired.

## Removing

- **Computer:** remove NX Bridge in the Windows settings, under *Apps*. You are asked whether to delete the settings and pairings too. Backups and WinFsp stay.
- **Console:** turn it off and delete these folders from the SD card:
  - `atmosphere/contents/42004E5842524700`
  - `nxbridge` (the console's key and the paired computers)
  - `config/nx-bridge` (a log)

If you lose a paired computer, put the SD card into the one you still use and end all other pairings with this command in PowerShell. Replace `E:` with the drive of the card.

```powershell
& "$env:LOCALAPPDATA\Programs\NX Bridge\nxbridge.exe" unpair-others E:
```

## If it does not work

| What you see | What to do |
|---|---|
| The console was not found | Check that it is on, not in sleep mode, and in the same network. Guest networks often keep devices apart. |
| The console does not accept this computer | Pair them again with the SD card. |
| WinFsp is not installed | Install it from the window of NX Bridge. |
| The console does not start any more | Turn it off, delete `atmosphere/contents/42004E5842524700` from the SD card and try again. |

---

# はじめに

> まだリリースはありません。最初のリリースでの使い方を説明しています。

## 必要なもの

- Windows 11のPC
- [Atmosphère](https://github.com/Atmosphere-NX/Atmosphere)が動くNintendo Switch（PCと同じローカルネットワークに接続）
- 登録のときに1回だけ、SwitchのSDカードをPCに入れること

動作を試したのは、初期型のSwitch、本体バージョン23.6.0、Atmosphère 1.12.3、FAT32のSDカードの組み合わせです。ほかの環境でも動く可能性はありますが、試していません。

## インストール

1. **PC:** `nx-bridge-setup.exe` を実行します。NX Bridgeは、現在のユーザーだけにインストールされます。管理者の許可が必要なのは、ドライブの表示に使うWinFspだけです。
2. **Switch:** 電源を切り、SDカードをPCに入れます。Switch用パッケージの `atmosphere` フォルダーを、SDカードへコピーします。同じ名前のフォルダーは統合されます。ほかのファイルを置き換える必要はありません。
3. **登録:** NX Bridgeの画面の「Switchを追加」でSDカードを選び、登録します。
4. SDカードを取り出してSwitchに戻し、電源を入れます。

Switchの電源が入っていて同じネットワークにあれば、SDカードがエクスプローラーにドライブとして表示されます。接続の状態は、通知領域のアイコンで確認できます。

インストーラーには署名がありません。そのため、Windowsが警告を表示します。スマート アプリ コントロールが有効なPCでは実行できません。必ず[このプロジェクトのリリース](https://github.com/0xmorarin/NX-Bridge/releases)から入手し、SHA-256が記載と一致することを確認してください。

## できること

- SDカードのファイルの閲覧とコピー。ドライブは読み取り専用です。SDカードの内容を変更したり削除したりすることはできません。
- Switchごとの名前の設定。複数のSwitchを同時に接続できます。

スリープ中のSwitchには接続できません。復帰すると、ドライブは自動で再び表示されます。

## 更新

- **PC:** 新しいインストーラーを実行します。設定と登録は残ります。
- **Switch:** 電源を切り、新しいパッケージの `atmosphere` フォルダーをSDカードへコピーします。登録は残ります。

## 削除

- **PC:** Windowsの設定の「アプリ」から削除します。設定と登録も削除するかどうかを確認されます。バックアップとWinFspは残ります。
- **Switch:** 電源を切り、SDカードから次のフォルダーを削除します。
  - `atmosphere/contents/42004E5842524700`
  - `nxbridge`（Switchの鍵と、登録したPCの一覧）
  - `config/nx-bridge`（ログ）

登録済みのPCを紛失した場合は、今も使っているPCにSDカードを入れ、PowerShellで次のコマンドを実行してください。ほかのPCの登録がすべて解除されます。`E:` はSDカードのドライブに置き換えてください。

```powershell
& "$env:LOCALAPPDATA\Programs\NX Bridge\nxbridge.exe" unpair-others E:
```

## うまく動かないとき

| 表示や症状 | 対処 |
|---|---|
| Switchが見つからない | 電源が入っていて、スリープ中ではなく、同じネットワークにあることを確認してください。ゲスト用ネットワークでは、機器どうしの通信が遮断されることがあります。 |
| SwitchがこのPCを受け付けない | SDカードを使って登録し直してください。 |
| WinFspがない | NX Bridgeの画面からインストールしてください。 |
| Switchが起動しなくなった | 電源を切り、SDカードの `atmosphere/contents/42004E5842524700` を削除してから、もう一度起動してください。 |
