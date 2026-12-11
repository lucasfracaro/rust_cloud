# rust_cloud privacy policy

*Last updated: 2026-12-11*

rust_cloud is a desktop program that runs on your own computer and shows your cloud storage
(such as Google Drive) as folders. It has no servers of its own.

## What it accesses

When you connect an account, you sign in on the provider's own page and allow rust_cloud to
read and change the files in that account. rust_cloud uses this access only to list your files,
download the ones you open and, in later versions, upload the changes you make in the folder.

## Where your data goes

- File names, folders and file contents go only between your computer and your cloud provider.
- The sign-in token is stored in your desktop keyring (KWallet or GNOME Keyring) on your
  computer.
- The list of files and the downloaded copies are stored in your home folder
  (`~/.local/share/rust_cloud`).
- Nothing is sent to the authors of rust_cloud or to anyone else. There is no analytics,
  telemetry or advertising.

## Google user data

rust_cloud's use and transfer of information received from Google APIs adheres to the
[Google API Services User Data Policy](https://developers.google.com/terms/api-services-user-data-policy),
including the Limited Use requirements. Google user data is not transferred to third parties,
not used for advertising, and not read by humans.

## Removing access

`rust_cloud account remove <name>` revokes the access and deletes the local data of that
account. You can also revoke it at any time at
[myaccount.google.com/permissions](https://myaccount.google.com/permissions).

## Contact

Open an issue at [github.com/lucasfracaro/rust_cloud](https://github.com/lucasfracaro/rust_cloud/issues).
