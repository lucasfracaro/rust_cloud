# rust_cloud

Your clouds as folders on the Linux desktop, the way Google Drive for Desktop works on Windows:
every file shows up in a normal folder, is downloaded only when opened, and can be kept offline
or freed with a right click in Dolphin. Several clouds and accounts at once, each in its own
folder (`~/Clouds/Google Drive`, `~/Clouds/MEGA`…). Focused on KDE Plasma.

[Português](README.pt-BR.md)

## Status

Early work. Stages **E0** and **E1** are in: sign-in through the browser, a local copy of the
Drive tree (SQLite) kept up to date with the Drive change feed, and a read-only folder per account
(FUSE) whose files are downloaded in 4 MB chunks as programs read them. Writing comes in E2.

| Stage | What | State |
| --- | --- | --- |
| E0 | Sign-in, several accounts, listing and change feed, CLI | done |
| E1 | Read-only FUSE folder, files downloaded on open, cache, Dolphin Places | done |
| E2 | Writing: create, edit, rename, move, delete (to the cloud's trash), upload queue | |
| E3 | File states, "Keep on this device" / "Free up space" in Dolphin, tray icon | |
| E4 | Dolphin overlay icons, settings window, Google Docs as links | |
| E5 | More clouds through rclone (MEGA, OneDrive, Dropbox…), mirrored folders, AUR | |

## Design

- A user service in Rust keeps each account's tree in SQLite. Listings are answered from there,
  so the file manager never waits for the network; only file contents are fetched, on demand.
- Each account is mounted with FUSE, so the folder works in every program, not only in Dolphin.
- Deleting in the folder sends the file to the cloud's trash. "Free up space" deletes only the
  local copy.
- Providers implement one `Backend` trait (`src/backend`). Google Drive is native; other clouds
  will go through `rclone rcd`, without the user having to configure rclone.

## Try it

```sh
cargo build --release
./target/release/rust_cloud account add gdrive   # opens the browser to sign in
./target/release/rust_cloud ls "Google Drive" -l
./target/release/rust_cloud status
./target/release/rust_cloud daemon               # mount ~/Clouds/<name> and keep it in sync
./target/release/rust_cloud service install      # or run it in the background at login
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
