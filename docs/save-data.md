# Save data

[日本語](#セーブデータ)

> Backing up save data is being tested and is not part of any release yet.

## What can be backed up

NX Bridge copies the save data of games to a folder on your computer: that of users and of the console, data a game received (BCAT), and caches. It never offers save data of the system.

- **The game must not be running.** That includes games that are suspended while you are in the HOME menu. If NX Bridge cannot tell whether the game is running, it does not touch its save data.
- Save data is listed whether or not its game is running. Listing shows which save data exists and does not open it.
- Other games do not matter. You can play one game while the save data of another is backed up.
- If you start the game during its backup, the backup ends and nothing incomplete is kept. Back it up again after you have closed the game. NX Bridge notices the start within a moment, not before it.
- NX Bridge never closes a game.
- Backups cannot be restored with NX Bridge yet.

sysMMC and emuMMC have separate save data. NX Bridge shows the save data of the one that is running, and notes in each backup where it came from.

To tell several emuMMCs apart, NX Bridge uses the place that is set in `emuMMC/emummc.ini`. It cannot notice if your boot loader starts another one than this file says, or if you use a copy of the SD card. If the file does not tell, the backup is marked as `emuMMC (?)`.

## Where backups are

Each backup is a folder of its own, with a description and, in the folder `files`, the save data exactly as it was on the console. Open it from the window of NX Bridge. **Check** compares it with its description.

If there are more than a few, you can search for a title ID, a date, a user, or the name of a console. **Activity** shows which backups were made lately, and which failed and why.

## Automatic backups

With **Back up automatically when save data has changed**, NX Bridge looks for changes while the console is connected: soon after connecting, and then every 15 minutes. It backs up only what has changed since the last backup, and only save data of users and of the console, not caches or received data.

- If a game is running at that time, NX Bridge waits until it has ended, and then backs it up within about a minute.
- Of each save data, the newest 20 automatic backups are kept. Older ones are deleted only after the new one has been stored and all of it has been checked.
- Of an emuMMC, all automatic backups are kept, as NX Bridge cannot be certain that it is the same one as before (see above). Delete those that you do not need yourself. After each start of the console, NX Bridge also reads each save data once to compare it with its backup.
- If the backup of the present save data turns out to be damaged, a new one is made.
- Backups that you made yourself are never deleted automatically. Neither are those that do not say how they were made, which test versions of NX Bridge left, or whose description is damaged.
- If there is too little space for a new backup, the old ones stay and the window tells you.
- If the console cannot tell which emuMMC it runs, there are no automatic backups. You can still make them yourself.

This is off until you turn it on, for each console.

## How it is separated

The right to read all save data is, on this system, also the right to change it. So a second, small system module has it, and the one that talks to your network does not.

| | `42004E5842524700` | `42004E5842524701` |
|---|---|---|
| Purpose | network, SD card | reading save data |
| Access to save data | no | yes |
| Access to the network | yes | no |

The second module contains no functions for writing save data, and accepts only requests for listing and reading.

**This limits the damage of ordinary mistakes. It is not a guarantee against attackers.** A program that has taken over the first module, or any other program with enough rights on the console, may be able to pretend to be someone else. A program that can write to the SD card can replace any module on it.

If the second module stops working, the SD card stays available. NX Bridge then waits at most a few seconds for an answer about save data.

## Turning it off

The second module is a folder of its own on the SD card, `atmosphere/contents/42004E5842524701`. Without it, everything else works as before, and NX Bridge says that the console does not offer its save data. To remove it, turn the console off, delete this folder and turn the console on again.

---

# セーブデータ

> セーブデータのバックアップは試験中で、まだどのリリースにも含まれていません。

## バックアップできるもの

NX Bridgeは、ゲームのセーブデータをPCのフォルダーへコピーします。対象は、ユーザーのセーブデータ、本体のセーブデータ、ゲームが受信したデータ（BCAT）、キャッシュです。システムのセーブデータは扱いません。

- **対象のゲームが起動していないことが条件です。** HOMEメニューに戻って中断しているゲームも対象外です。起動しているかどうかを確認できない場合も、セーブデータには触れません。
- セーブデータの一覧は、ゲームが起動していても表示されます。一覧は、どのセーブデータがあるかを示すだけで、中身は開きません。
- ほかのゲームは起動していてもかまいません。あるゲームを遊びながら、別のゲームのセーブデータをバックアップできます。
- バックアップ中に対象のゲームを起動すると、バックアップは中止され、途中のデータは残りません。ゲームを終了してから、もう一度行ってください。NX Bridgeがゲームの起動に気付くのは、起動の直後です。起動の前に知ることはできません。
- NX Bridgeがゲームを終了させることはありません。
- NX Bridgeでの復元には、まだ対応していません。

sysMMCとemuMMCのセーブデータは別のものです。NX Bridgeは起動しているほうのセーブデータを表示し、どちらのものかをバックアップに記録します。

複数のemuMMCは、`emuMMC/emummc.ini` に設定された保存場所で見分けます。ブートローダーがこのファイルと違うemuMMCを起動した場合や、SDカードの複製を使った場合は区別できません。ファイルから分からないときは、バックアップに `emuMMC (?)` と表示します。

## バックアップの保存場所

バックアップは1件ごとに独立したフォルダーです。説明ファイルと、`files` フォルダーに入ったセーブデータ（Switchにあったままの内容）で構成されます。NX Bridgeの画面から開けます。「**検査**」を選ぶと、内容を説明ファイルと照合します。

件数が増えると、タイトルID、日付、ユーザー、Switchの名前で検索できます。「**最近の操作**」には、最近作成したバックアップと、失敗したものの理由が表示されます。

## 自動バックアップ

「**セーブデータが変わったら自動でバックアップする**」を有効にすると、Switchとの接続中にセーブデータの変化を確認します。確認するのは、接続した直後と、その後15分ごとです。前回のバックアップから変わったものだけを保存します。対象は、ユーザーと本体のセーブデータです。キャッシュや受信データは含みません。

- 確認したときにゲームが起動中だった場合は、終了を待ち、終了後およそ1分以内にバックアップします。
- 自動バックアップは、セーブデータごとに新しい20個を残します。古いものを削除するのは、新しいバックアップを保存し、その全体を検査した後です。
- emuMMCの自動バックアップは、すべて残します。前と同じemuMMCだと確実には言えないためです（上を参照）。不要なものは、自分で削除してください。また、Switchを起動するたびに一度だけ、各セーブデータを読み取ってバックアップと比べます。
- 今のセーブデータのバックアップが壊れていた場合は、新しく作成します。
- 自分で作成したバックアップを自動で削除することはありません。作成方法が記録されていないもの（以前の試験版で作成）や、説明ファイルが壊れているものも削除しません。
- 空き容量が足りず新しいバックアップを保存できない場合、古いものは残り、画面に表示されます。
- どのemuMMCが起動しているかを判別できない場合、自動バックアップは行いません。手動でのバックアップはできます。

最初は無効です。Switchごとに有効にできます。

## 分離のしくみ

このシステムでは、すべてのセーブデータを読む権限は、書き換える権限も兼ねています。そのため、この権限は小さな2つ目のシステムモジュールだけに持たせ、ネットワークと通信するモジュールには持たせていません。

| | `42004E5842524700` | `42004E5842524701` |
|---|---|---|
| 役割 | 通信、SDカード | セーブデータの読み取り |
| セーブデータへのアクセス | なし | あり |
| ネットワークの使用 | あり | なし |

2つ目のモジュールには、セーブデータへ書き込む関数が含まれておらず、一覧と読み取りの要求だけを受け付けます。

**これは通常の不具合による被害を抑えるためのもので、攻撃に対する保証ではありません。** 1つ目のモジュールを乗っ取ったプログラムや、本体で十分な権限を持つほかのプログラムは、別のプログラムになりすませる可能性があります。SDカードに書き込めるプログラムは、カード上のどのモジュールも差し替えられます。

2つ目のモジュールが動かなくなっても、SDカードは引き続き使えます。その場合、NX Bridgeがセーブデータについての応答を待つのは、長くても数秒です。

## 無効にする方法

2つ目のモジュールは、SDカードの独立したフォルダー `atmosphere/contents/42004E5842524701` に入っています。このフォルダーがなくても、ほかの機能はそのまま使えます。その場合、NX Bridgeはセーブデータを読み取れないと表示します。取り除くには、本体の電源を切り、このフォルダーを削除してから電源を入れてください。
