# rust_cloud

Your clouds as folders on the Linux desktop, the way Google Drive for Desktop works on Windows:
every file shows up in a normal folder, is downloaded only when opened, and can be kept offline
or freed with a right click in Dolphin. Several clouds and accounts at once, each in its own
folder (`~/Clouds/Google Drive`, `~/Clouds/MEGA`…). Focused on KDE Plasma.

[Português](README.pt-BR.md)

## Status

Early work. Stages **E0** to **E4** are in: a setup window that signs in through the browser,
a local copy of the Drive tree (SQLite) kept up to date with the Drive change feed, and a folder
per account (FUSE) whose files are downloaded in 4 MB chunks as programs read them. Files can be
created, edited, moved and deleted there; changes go up through a queue that survives being
offline and keeps both versions when a file changed in the cloud too. Dolphin shows each file's
state (cloud = online only, green check = on this computer, filled check = always kept here,
arrows = syncing, red X = could not be sent) and has **Keep on this device** / **Free up space**
in the context menu. A tray icon shows the sync state, pauses syncing and opens the folders.

| Stage | What | State |
| --- | --- | --- |
| E0 | Sign-in, several accounts, listing and change feed, CLI | done |
| E1 | Read-only FUSE folder, files downloaded on open, cache, Dolphin Places | done |
| E2 | Writing, upload queue, conflict copies, setup window, download and delete modes | done |
| E3 | File states, "Keep on this device" / "Free up space" in Dolphin, tray icon, notifications | done |
| E4 | Dolphin overlay icons, settings window, Google Docs as links | done |
| E5 | Backup of PC folders (Documents, Desktop, Pictures…), per folder: sync or delete only here | done |
| E6 | More clouds through rclone (MEGA, OneDrive, Dropbox…), AUR | |

## Design

- A user service in Rust keeps each account's tree in SQLite. Listings are answered from there,
  so the file manager never waits for the network; only file contents are fetched, on demand.
- Each account is mounted with FUSE, so the folder works in every program, not only in Dolphin.
- Each account chooses, in the setup window:
  - **Downloads**: on demand (a file comes down when opened) or everything kept on this computer.
  - **Deleting**: in the cloud too (to the cloud's trash), or only here: the local copy goes and
    the file stays in the folder as "online only", since the folder shows what is in the cloud.
    A file that was never downloaded only exists in the cloud, so in the first mode deleting it
    deletes it there.
- Dolphin's "Move to Trash" follows the same choice; the trash folder inside the cloud folder
  stays on this computer.
- Temporary and lock files (`.~lock.*#`, `~$*`, `*.swp`, `*.part`…) stay on this computer.
- **Backup of PC folders** (Documents, Desktop, Pictures…), like the Drive app on Windows: each
  folder goes to `Computers/<this PC>/<folder>` in one cloud and chooses its mode:
  - **Sync**: both sides stay the same; deleting on one side deletes on the other (files on
    this computer go to the KDE trash, files in the cloud to the cloud's trash).
  - **Delete only on this PC**: the cloud keeps a copy of what is deleted here. Deleting such a
    file in the cloud folder, where it is the only copy left, asks twice.

  Changes here are seen through inotify and changes in the cloud through the change feed: no
  scanning loop. A file changed on both sides keeps both versions. If most of a folder's files
  vanish from the cloud at once, nothing is deleted here and a notice says so. The same folder
  in more than one cloud is possible but off by default (it costs little processing, but more
  internet and cloud space).
- Providers implement one `Backend` trait (`src/backend`). Google Drive is native; other clouds
  will go through `rclone rcd`, without the user having to configure rclone.

## Install

```sh
./install.sh
```

Builds the program (needs `rust` and `fuse3`; the Dolphin plugins need `cmake`), installs it in
`~/.local/bin` with a **rust_cloud** entry in the application menu and the Dolphin plugins in
`~/.local` (they show up after logging out and in once), and opens the setup window. There you connect an
account, choose its folder (type a path or **Browse…**), the download and delete modes, and the
background service is set up to start with the session. Nothing else to run. On Arch,
`packaging/arch/PKGBUILD` builds a package.

The same from a terminal:

```sh
rust_cloud account add gdrive --folder ~/Drive --download on-demand --delete cloud
rust_cloud account set "Google Drive" --delete here
rust_cloud status
rust_cloud ls "Google Drive" -l
rust_cloud keep ~/Clouds/Google\ Drive/Photos   # keep on this device
rust_cloud free ~/Clouds/Google\ Drive/Photos   # free up space
rust_cloud backup add ~/Documents --mode sync    # back up a PC folder (--mode here: delete only on this PC)
rust_cloud backup list
```

Without a cloud account, a local folder can play the cloud:
`rust_cloud account add localdir --path ~/some/folder --name Test`.

`getfattr -n user.cloud.state FILE` tells whether a file is `online`, `partial`, `cached` or a
`document` (Google Docs show up as `.desktop` links that open in the browser).

The sign-in token is kept in the desktop keyring (KWallet or GNOME Keyring, through
`secret-tool`).

### Google OAuth client

Google requires every app to be registered (an OAuth "client ID"); each user then signs in
with their own account. Until rust_cloud ships its own, create one:

1. In [Google Cloud Console](https://console.cloud.google.com/), create a project and enable the
   **Google Drive API**.
2. *Google Auth Platform → Branding*: fill in the app name and your e-mail. *Audience*: External,
   then **Publish app** (in "Testing", sign-ins expire after 7 days).
3. *Clients → Create client*: type **Desktop app**. Download the JSON.
4. Save it as `~/.config/rust_cloud/client.json`.

Unverified apps show a "Google hasn't verified this app" warning (Advanced → continue) and are
limited to 100 users.

## License

MIT
