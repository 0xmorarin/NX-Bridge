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
2. **Console:** turn it off and put its SD card into the computer. Copy the folder `atmosphere` from `nx-bridge-switch.zip` to the card. Folders with the same name are merged, and nothing else has to be replaced.
3. **Pairing:** in the window of NX Bridge, choose the SD card under *Add a console* and select **Pair**.
4. Eject the card, put it back into the console and turn the console on.

The SD card then appears as a drive in the Explorer whenever the console is on and in the same network. The icon in the notification area shows whether it is connected.

### Windows warns about the installer

NX Bridge is not signed, so Windows cannot tell who made it. Get it only from the [releases of this project](https://github.com/0xmorarin/NX-Bridge/releases), and compare its SHA-256 with the one given there: `Get-FileHash nx-bridge-setup.exe` in PowerShell shows it.

- **"Windows protected your PC"** (SmartScreen): *More info* shows the button *Run anyway*. This can come back with each new version.
- **Smart App Control:** if it is on, Windows blocks NX Bridge, and no exception can be made for a single program. NX Bridge cannot be used on such a computer for now. We do not recommend turning this protection off just for NX Bridge.
- On computers managed by a company or school, the administrators may have blocked such programs.

### If WinFsp is not installed

NX Bridge is installed anyway, but the SD card does not appear as a drive until WinFsp is there. The installer tells you why it is missing:

| Reason | What to do |
|---|---|
| Administrator rights were not granted | Choose *Retry* and agree, or ask an administrator to install WinFsp. |
| Its installation failed | Choose *Retry*, or restart Windows and run the installer again. The number shown is that of the Windows Installer. |
| You chose not to install it | Install it later with **Get WinFsp** in the window of NX Bridge, or run the installer again. |

## What you can do

- Look at and copy the files on the SD card. The drive is read-only: nothing on the card can be changed or deleted with it.
- Give each console a name. Several consoles can be connected at the same time.

The console is not reachable while it sleeps. The drive comes back by itself afterwards.

## Updating

- **Computer:** run the new installer. Settings and pairings stay. It closes the program in the notification area by itself. If that does not end, or the window of NX Bridge is open, nothing is changed and you are asked to close it.
- **Console:** turn it off and copy the folder `atmosphere` from the new `nx-bridge-switch.zip` to the SD card. It stays paired.

## Removing

- **Computer:** remove NX Bridge in the Windows settings, under *Apps*. You are asked whether to delete the settings and pairings too. Backups, WinFsp and any other files stay, even in the same folder.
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
2. **Switch:** 電源を切り、SDカードをPCに入れます。`nx-bridge-switch.zip` の中の `atmosphere` フォルダーを、SDカードへコピーします。同じ名前のフォルダーは統合されます。ほかのファイルを置き換える必要はありません。
3. **登録:** NX Bridgeの画面の「Switchを追加」でSDカードを選び、登録します。
4. SDカードを取り出してSwitchに戻し、電源を入れます。

Switchの電源が入っていて同じネットワークにあれば、SDカードがエクスプローラーにドライブとして表示されます。接続の状態は、通知領域のアイコンで確認できます。

### Windowsの警告について

NX Bridgeには署名がないため、Windowsは作成者を確認できません。必ず[このプロジェクトのリリース](https://github.com/0xmorarin/NX-Bridge/releases)から入手し、SHA-256が記載と一致することを確認してください。SHA-256は、PowerShellの `Get-FileHash nx-bridge-setup.exe` で表示できます。

- **「WindowsによってPCが保護されました」**（SmartScreen）: 「詳細情報」を選ぶと「実行」ボタンが表示されます。新しいバージョンのたびに表示されることがあります。
- **スマート アプリ コントロール:** 有効なPCではNX Bridgeの実行がブロックされ、特定のプログラムだけを許可することはできません。現時点では、そのようなPCでNX Bridgeは使えません。NX Bridgeのためだけにこの保護を無効にすることは推奨しません。
- 会社や学校が管理するPCでは、管理者がこのようなプログラムを禁止している場合があります。

### WinFspがインストールされなかった場合

NX Bridge自体はインストールされますが、WinFspを入れるまでSDカードはドライブとして表示されません。インストーラーに理由が表示されます。

| 理由 | 対処 |
|---|---|
| 管理者の許可が得られなかった | 「再試行」を選んで許可するか、管理者にWinFspのインストールを依頼してください。 |
| WinFspのインストールに失敗した | 「再試行」を選ぶか、Windowsを再起動してからインストーラーをもう一度実行してください。表示される番号は、Windowsインストーラーのものです。 |
| 自分で選択を外した | NX Bridgeの画面の「WinFspを入手」から後で入れるか、インストーラーをもう一度実行してください。 |

## できること

- SDカードのファイルの閲覧とコピー。ドライブは読み取り専用です。SDカードの内容を変更したり削除したりすることはできません。
- Switchごとの名前の設定。複数のSwitchを同時に接続できます。

スリープ中のSwitchには接続できません。復帰すると、ドライブは自動で再び表示されます。

## 更新

- **PC:** 新しいインストーラーを実行します。設定と登録は残ります。通知領域のプログラムは自動で終了します。終了できない場合や、NX Bridgeの画面が開いている場合は、何も変更せずに、閉じるよう案内します。
- **Switch:** 電源を切り、新しい `nx-bridge-switch.zip` の中の `atmosphere` フォルダーをSDカードへコピーします。登録は残ります。

## 削除

- **PC:** Windowsの設定の「アプリ」から削除します。設定と登録も削除するかどうかを確認されます。バックアップ、WinFsp、そのほかのファイルは、同じフォルダーにあっても残ります。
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
