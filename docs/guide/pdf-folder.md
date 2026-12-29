[← Documentation index](../README.md)

# Your manuals as a folder (WebDAV, NAS, Nextcloud)

Manual Hive can keep all your manuals as normal, neatly named files:

```
Kitchen/
  Bosch SMV4HCX48E/
    Instruction manual.pdf
    Installation.pdf
Basement - Boiler room/
  Vaillant ecoTEC/
    Operating manual.pdf
Inbox/
  Not filed yet.pdf
```

One folder per room, one per device inside it, and `Inbox/` for what belongs to no
device yet. Rename or move something in Manual Hive and the folder follows within a
few seconds. Web links and documents that stay in Paperless-ngx have no file here and
are left out.

There are three ways to use it, all under **Manage › PDF folder** (admins), all off
until you set them up, and you can combine them:

| | What it does | Good for |
|---|---|---|
| **Open it over WebDAV** | Serves the folder read-only at `/dav/` | A file manager, a tablet or e-reader app |
| **Copy to a folder on the server** | Writes the files to a folder you choose | A NAS share, Syncthing, your own backup |
| **Copy to a WebDAV server** | Sends the files to another server | Nextcloud, ownCloud, a NAS with WebDAV |

**Receipts and warranty papers are left out** unless you tick "Include receipts and
warranty papers", which applies to all three.

## Open it over WebDAV

1. Turn it on and create a password for each device or app (shown once).
2. Connect to the address on the page, for example `https://manuals.example.com/dav/`,
   with any user name and that password.
   - **macOS:** Finder › Go › Connect to Server.
   - **Windows:** "Map network drive". Windows only signs in over `https://`.
   - **GNOME / KDE:** `davs://manuals.example.com/dav/` or
     `webdavs://manuals.example.com/dav/`.

The folder is read-only. Each password shows the [spaces](spaces.md) of the person who
created it and works nowhere else; revoke it on the same page. If a reverse proxy
sends people to a login page first, let `/dav` through: Manual Hive checks the password
itself. The proxy must also pass the methods `PROPFIND` and `OPTIONS`.

## Copy to a folder on the server

Enter the full path of an existing folder, as the server sees it. New files get the
folder's own permissions.

- **Docker:** mount the folder into the container and enter the path inside it.
  The container's user needs to be able to write there.

  ```yaml
  volumes:
    - /mnt/nas/manuals:/sync
  ```

- **Home Assistant app:** use a folder below `/share`.
- **DietPi / Debian (systemd):** the service may only write to its own folders. Allow
  the new one with `systemctl edit manualhive`, then restart the service:

  ```ini
  [Service]
  ReadWritePaths=/mnt/nas/manuals
  ```

The folder must be outside Manual Hive's data folder and must not overlap with the
watch folder.

## Copy to a WebDAV server

Enter the address of the folder, a user name and a password. For Nextcloud the address
is `https://cloud.example.com/remote.php/dav/files/NAME/Manuals`; create an app
password under Settings › Security there. The last folder is created if it is missing.

Every request is in the internet activity log, and the switch "PDF folder on a WebDAV
server" under Manage › Settings › Internet access stops it. Plain `http://` addresses
only work in your home network. If the server answers with a redirect, enter the
address it points to: redirects are not followed, so your password stays with the
server you named.

## What the copies do and don't do

- **It goes one way.** Changes you make to a copied file are replaced, and files you
  delete come back. To add manuals from a folder, use the watch folder (Manage › Import
  sources).
- **Your own files are safe.** Manual Hive writes a list, `.manualhive-sync.json`, into
  the folder and only touches the files on it. If another file already has the name it
  needs, that manual is left out and the page tells you.
- **It stops and asks** when the list has disappeared (often a share that is not
  mounted), when another Manual Hive keeps the folder, or when most files would be
  removed at once (for example after restoring an old backup). Check the folder, then
  press "Go ahead".
- **Both copies hold the manuals of all spaces**, so choose a folder only the right
  people can open.
- Turning a copy off leaves its files where they are.

The [readable mirror](first-steps.md) in the data folder (`library/`) is separate: it
always exists, also holds receipts and device details, and is meant for the day you
stop running Manual Hive.
