<p align="center"><img src="design/readme/mark.svg" width="72" height="72" alt=""></p>
<h1 align="center">Attic</h1>
<p align="center"><b>Add storage to your PC without buying a drive</b></p>
<p align="center"><a href="https://attic.arunprakashg.com">Website</a> &nbsp; <a href="#use-it">Use it</a> &nbsp; <a href="#how-fast-it-is">Speed</a> &nbsp; <a href="#how-it-works">How it works</a> &nbsp; <a href="#know-this-before-you-rely-on-it">Limits</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="design/readme/hero-dark.webp">
  <img src="design/readme/hero-light.webp" alt="Attic open in a file manager. A 4.2 GB video from it plays after 74 MB have been downloaded.">
</picture>

Attic looks like a folder. The files live in your own Cloudflare R2 or AWS S3 storage, and download only when you open them.

- **Every file is listed.** Names, sizes and dates are always on your PC. Contents arrive when you open a file.
- **Only the part you need.** Files are read in pieces of 128 KB, so a jump in a video downloads only that part.
- **What you used stays close.** Recent files are kept on your SSD, up to a size you choose.
- **An ordinary folder.** Git, compilers and SQLite work in it, and so do hard links.
- **Works offline** with what is on your PC. Changes are sent when you're back.
- **One drive on several computers.** Changes from each one show on the others. If two change the same file, both versions stay. New, and not in release 0.1.0.
- **Encrypted before upload**, if you choose so when you make the drive. Your storage provider then holds only data that it can't read. New, and not in release 0.1.0.

> [!WARNING]
> Attic is experimental. Expect bugs, and changes in how it stores files.
>
> It isn't a backup: a file you delete here is gone from your storage too. Keep another copy of anything you can't lose.

It runs on Linux and is in daily use on its maker's own PC. The [latest release](https://github.com/ArunPrakashG/attic/releases/latest) has a ready-made program for 64-bit Intel and AMD PCs.

## Use it

You need a Linux with systemd, a bucket, and an access key for it. Download the [latest release](https://github.com/ArunPrakashG/attic/releases/latest), then:

```sh
tar xf attic-*-x86_64-linux.tar.gz && cd attic-*-x86_64-linux/
./install.sh <bucket url> <folder> <cache MB> [key file of the bucket] [key file of the drive]
```

To build it yourself, install Rust and run `cargo build --release` in a copy of this repository, then the same `./install.sh`.

The key file of the bucket has the key id on line 1 and the secret on line 2, and mode 600. The one of the drive is only for [encryption](#encryption). After that the drive starts with your PC.

```sh
sudo attic status ~/.cache/attic   # connection, what is not sent yet, how much is kept here
sudo attic sync ~/.cache/attic     # waits until everything is in the bucket
```

In the file manager Folio, the plugin in `folio/` shows the used space and the monthly cost in the sidebar, and says when something is still being sent.

## How fast it is

Attic beside other open source tools that turn cloud storage into a folder. Same files, same PC, same 158 Mbps line and Cloudflare R2, nothing cached, in seconds:

| Job | Attic | ZeroFS | JuiceFS | geesefs | rclone |
|---|---:|---:|---:|---:|---:|
| 1,000 small files, one by one | **1.5** | 2.5 | 95 | 98 | 106 |
| 10,000 small files, 32 at once | **1.8** | 3.5 | 30 | 31 | 37 |
| Ten jumps inside a 512 MB file | **0.99** | 2.2 | 3.1 | 2.9 | 15 |
| List every folder of 10,000 files | **0.23** | 1.07 | 1.02 | over 300 | 142 |
| A whole 512 MB file | **26.5** | 29.1 | 27.6 | 27.5 | 30.9 |

A large file comes in at your full network speed, so a faster line makes that faster. Attic was tuned on this PC and this line, so the gap may be smaller elsewhere.

Attic beside a 3.5" magnetic hard disk (7,200 rpm), with 5 GB of the PC's SSD as the cache, in seconds:

| Saving and working | Attic | 3.5" hard disk |
|---|---:|---:|
| 100 saved changes in a database | **1.1** | 8.8 |
| Save a 1.2 GB film | **1.3** | 8.6 |
| Import 600 photos (2.5 GB) | **4.4** | 23.2 |
| Build the site of a web project for the first time | **3.2** | 5.3 |
| Install a web project's packages | **2.6** | 3.4 |
| Unzip 11,755 files | 3.8 | 3.5 |
| Copy 50 photos that are not on the PC | 18.6 | 4.9 |

Saving is done when the file is on the PC. The upload follows in the background: the 2.5 GB of photos took about two minutes.

| Opening and using files | On the PC (cached) | 3.5" hard disk | First time (uncached) |
|---|---:|---:|---:|
| Search 12,000 files for a word | **0.5** | 60 | 4.4 |
| 200 lookups in a 400 MB database | **0.1** | 1.8 | 29 |
| `git status` in a web project | **0.02** | 0.2 | 0.8 |
| Open a folder of photos (23 previews) | **0.2** | 1.4 | 6.5 |
| Look at 30 photos, 4 MB each | **1.0** | 2.7 | 9.1 |
| Jump to 8 places in a film | **1.5** | 1.7 | 15.4 |
| Start a 1.2 GB film | 0.6 | 0.5 | 2.0 |

The last column depends on your network speed. Lookups in a large database are slow the first time, because each one is a trip to the storage. All numbers, with how they were measured, are in [bench/RESULTS.md](bench/RESULTS.md).

## Know this before you rely on it

- **Experimental.** It has run on one PC so far.
- **When a save is safe.** A file is on your SSD within about half a second of being closed, and at once when the program asks for it (`fsync`). It reaches your storage a few seconds later.
- **Several computers need a version newer than 0.1.0 on all of them.** With 0.1.0, only one computer may use a drive. Once a newer version has written to a drive, 0.1.0 can't open it any more.
- **Encryption is new, and a choice for new drives only.** Nobody else has checked it. Without it, R2 and S3 encrypt what they keep, but they hold the key.
- **Only Attic can read its storage.** Files are packed and compressed in the bucket.
- **Previews of photos and videos are made while the file is on your PC.** In a version newer than 0.1.0 they are kept on the drive, in the hidden folder `.attic-previews`, so that the file manager Folio can show a folder without downloading the photos. They take about 2% of the space of the photos. Photos that were on the drive before get one when you next open them. Other file managers have not been tried. `nopreviews` at the end of the `attic mount` line turns it off.
- **File tags work on Linux only.** Tags and notes that programs attach to a file (extended attributes, the `user.*` ones) are kept in a version newer than 0.1.0, up to 128 KB for each file. macOS can't use them on a drive that is mounted this way. When two computers tag the same file before they heard of each other, it keeps the tags of both, and a tag that one of them took off can come back.

Next comes a Mac version that is ready for real files.

## Encryption

Make a key, copy it to a safe place outside this PC, and give it to the installer:

```sh
./attic new-key ~/.config/attic/drive.key
./install.sh <bucket url> <folder> <cache MB> <key file of the bucket> ~/.config/attic/drive.key
```

**Without that file nobody can read the drive, and that includes you.** There is no way to recover it. Every other computer that uses the drive needs a copy.

- File contents, names, folders, sizes and dates are encrypted on your PC with AES-256-GCM before they are sent.
- Opening a part of a file still downloads only that part.
- Data that was changed, moved around or replaced in the bucket is refused, and you get an error.
- Your provider still sees how many objects there are, how large they are, and when each is written and read.
- Someone who can write to the bucket can delete your data, as without encryption. They can also hold back the newest changes, or put back an older state of the whole drive. A computer that knew the newer state notices that and stops sending. One that opens the drive for the first time does not.
- The files that Attic keeps on your PC are not encrypted by it. Disk encryption does that.
- It is a choice for a new, empty bucket. To encrypt a drive that you have, make a second one and copy the files over.
- Use a key of its own for every drive.

## One drive on several computers

Install Attic on each of them with the same bucket. Each has its own cache and can work offline.

- A change shows on the others about five seconds after it was made, plus the time its upload takes. When nobody has worked on a computer for five minutes it looks every 30 seconds, and the first change after a new computer joins can take a minute.
- When two computers changed the same file before they heard of each other, the file keeps the version that was sent first. The other one stays beside it, as `report (from laptop, 2026-12-31).txt`.
- A file that one computer deleted and another one changed stays.
- There are no locks between computers. Don't keep a database or a virtual machine open on two of them at the same time.
- A program that has a file open can go on seeing its old content until it opens the file again.
- Deleted content leaves the bucket once every computer has heard of it. One that is away for more than a month no longer counts, and reads the list anew when it is back. If it still has changes that it never sent, it doesn't start, so that they aren't lost, and there is no tool yet to rescue them.

## macOS

An experiment so far, not for real files. `install.sh` is for Linux only. A Mac and a Linux PC sharing one drive has only been tried for a few minutes.

    cargo build --release --features nfs
    attic mount <bucket url> <mount point> <cache folder> <cache MB>
    attic unmount <cache folder>

- With `nfs` nothing has to be installed: macOS mounts the drive with its own NFS client, over a socket that only this user can reach. Without it, macFUSE 5.5 or newer is needed.
- Take the drive away with `attic unmount`. After an eject in the Finder or a plain `umount`, macOS may keep that program waiting for about five minutes. Nothing is lost by it.
- Copying many small files takes about 8 ms for each, most of it for the attributes that macOS adds.
- A power cut can take the last second of what was saved, as on the Mac's own disk.
- When Attic is killed while programs write, macOS can get stuck taking the mount away. Only a restart of the Mac clears that. What was synced is still there afterwards.
- Attributes that macOS adds to files are kept as `._name` files, which also show on Linux. The ones that only note which program made a file are dropped. A file with a resource fork cannot be copied onto the drive whole.
- Keep the cache folder out of Time Machine with `tmutil addexclusion <cache folder>`, because its files look far larger than they are. Do not put it in `~/Library/Caches`: programs that clean up empty that, and it holds changes that were not sent yet.

## How it works

Your app talks to the drive through FUSE. The list of files is a small database on your PC and takes at most about 60 MB of memory, however many files there are. Small files are packed together into 1 MiB blocks, large ones are cut into them, and each block is compressed in pieces of 128 KiB that can be fetched alone. Every change goes into a journal on your PC first, and from there to the bucket.

The cache takes at most the size you give it, counted as the disk stores it: where the disk compresses, as btrfs does on many Linux systems, about twice as much fits. It takes less when the disk is nearly full: a twentieth of the disk (256 MB to 10 GB) stays free. Results of a build, in folders that carry a `CACHEDIR.TAG` as those of cargo do, wait up to ten minutes before they are uploaded, because the next build often replaces them. Search indexers see only what is on your PC already. Space of deleted files is freed in the bucket in the background. While the drive is off its folder is locked, so nothing lands on the PC unnoticed.

<details>
<summary><b>The code, file by file</b></summary>

- `list.rs`: names, sizes and places are in an SQLite file on this PC, with a fixed amount of memory for the parts used last. A change goes into the list first and then into the journal; the list is committed when a new journal begins, so after a crash the journal repeats what the list does not have yet.
- `tree.rs`, `drive.rs`: small files are packed together in 1 MiB blocks in the order of the folders, large files are cut into 1 MiB blocks. A block is compressed as pieces of 128 KiB, so that a few KB can be fetched without the rest.
- `cache.rs`: what a program waits for is asked for alone, as pieces. Whole blocks and their neighbours follow as a guess: freely for one program that waits for one read at a time, sparingly when many reads wait at once, and further ahead only after most of the block before was read. The order in which files were first used is remembered and fetched ahead next time. A late request is asked twice.
- `journal.rs`: every change goes into a journal on this PC first. The bucket gets data segments (`seg/`), then one log object (`log/`) that makes them part of the drive, and now and then a new listing: `index` names the parts in `list/`, and only parts with changes are written again. When a segment holds mostly deleted content, what is left of it moves to a new one.
- `lock.rs`: the locks. Built with `--features lockcheck`, the program stops as soon as two threads take locks in an order that could ever make them wait for each other.
- `crypt.rs`: encryption. The key of the drive gives every object a key of its own (HKDF-SHA256). The list, the logs and the notes between computers are locked as a whole and bound to the name of their object. Content is locked in its pieces of 128 KiB after compressing, each with a random nonce, and bound to its object, its place there and a random number that the list has for this upload.
- `preview.rs`: small pictures of photos and videos. The desktop's own programs make them, as the owner of the drive and never as root, a few seconds after a file was closed. Each is an ordinary file on the drive, named after the number of its photo and with the photo's date. When a file manager opens a folder, links to them are put into `~/.cache/thumbnails`.
- `store.rs`: S3 requests and signatures. `main.rs`: the FUSE layer and the commands. `os.rs`: what Linux and macOS do differently.

`list=<MB>` after the cache size of `attic mount` changes the memory for the list; 16 is enough for a million files, a little slower.

</details>

Checks and benchmarks are described in [bench/README.md](bench/README.md).

---

Copyright 2026 [Arun Prakash](https://arunprakashg.com). Licensed under the [GNU AGPL, version 3](LICENSE): you may use, change and share Attic, and if you share a changed version or let people use one over a network, you must offer them its source under the same licence. The font of the site has [its own licence](site/public/font-license.txt).

Not connected with Cloudflare or Amazon.
