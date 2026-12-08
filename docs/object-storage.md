# Object storage: copying to and from S3

xs-rs can copy a directory tree into an S3 bucket and back again, with the same options as
any other copy:

```bash
xs-rs -a /srv/photos/ s3://my-backups/photos/            # upload
xs-rs -a --delete /srv/photos/ s3://my-backups/photos/   # upload, and remove what is gone
xs-rs -a s3://my-backups/photos/ /restore/photos/        # download
```

The first run uploads everything. Later runs upload only what changed and leave the rest
alone, as an ordinary xs-rs copy does: they compare sizes and modification times (or
checksums with `-c`) and upload only files that differ. File modes, modification times to the nanosecond, owners,
symlinks and empty directories come back as they went up.

It works with AWS S3 and with services that speak the S3 API (MinIO, Cloudflare R2,
Backblaze B2, Wasabi and others): see [Other S3-compatible services](#other-s3-compatible-services).
So far it has been tested against AWS S3 itself, and against a stand-in in the test suite;
the other services have not been tried yet.

## Contents

- [Setting up](#setting-up)
- [What you can do](#what-you-can-do)
- [How the tree is stored](#how-the-tree-is-stored)
- [What it costs](#what-it-costs)
- [What you see](#what-you-see)
- [Limits](#limits)
- [For developers](#for-developers)

## Setting up

xs-rs reads the same settings as the AWS command-line tools, so if `aws s3 ls s3://BUCKET/`
works, xs-rs works too.

**Credentials,** first found wins:

1. `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` (and `AWS_SESSION_TOKEN` for temporary
   credentials) in the environment;
2. the profile named by `AWS_PROFILE`, or `default`, in `~/.aws/credentials`
   (`AWS_SHARED_CREDENTIALS_FILE` names another file);
3. the same profile in `~/.aws/config`, if it holds keys itself.

Single sign-on (`aws sso login`), instance roles and `credential_process` are not read yet.
On such a machine, export the keys first:

```bash
eval "$(aws configure export-credentials --format env)"
```

**Region:** `AWS_REGION`, then `AWS_DEFAULT_REGION`, then the profile's `region` in
`~/.aws/config`, else `us-east-1`. A wrong region is corrected from the bucket's own answer,
so you only lose one request.

**Permissions** the credentials need on the bucket:

| Permission | Used for |
|---|---|
| `s3:ListBucket` | finding what is already there (every run) |
| `s3:GetObject` | downloads, and reading the index |
| `s3:PutObject` | uploads, and writing the index |
| `s3:DeleteObject` | `--delete` |
| `s3:AbortMultipartUpload` | cleaning up a large upload that failed |

### Other S3-compatible services

Set `AWS_ENDPOINT_URL_S3` (or `AWS_ENDPOINT_URL`) to the service's address. xs-rs then names
the bucket in the path (`https://HOST/BUCKET/KEY`), which every S3-compatible service accepts:

```bash
export AWS_ENDPOINT_URL_S3=https://ACCOUNT_ID.r2.cloudflarestorage.com   # Cloudflare R2
export AWS_ENDPOINT_URL_S3=https://s3.us-west-004.backblazeb2.com        # Backblaze B2
export AWS_ENDPOINT_URL_S3=http://minio.lan:9000                         # your own MinIO
export AWS_REGION=auto                                                    # R2 wants "auto"
```

`http://` is allowed for an endpoint you name, for a server on your own network. AWS itself
is always reached over HTTPS.

## What you can do

| You type | What happens |
|---|---|
| `xs-rs -a src/ s3://B/P/` | the contents of `src` become the objects `P/...` |
| `xs-rs -a src s3://B/P/` | `src` itself is copied: `P/src/...` |
| `xs-rs -a a/ b/ s3://B/P/` | several sources into one prefix, merged as for a directory |
| `xs-rs -a file.txt s3://B/P/` | one object, `P/file.txt` |
| `xs-rs -a file.txt s3://B/name.txt` | one object named `name.txt`, as `cp file.txt name.txt` |
| `xs-rs -a s3://B/P/ dst/` | the objects under `P/` become the contents of `dst` |
| `xs-rs -a s3://B/P/sub dst/` | `sub` itself: `dst/sub/...` |
| `xs-rs -a s3://B/P/file.txt dst/` | one object downloaded |
| `xs-rs -a s3://B/ dst/` | the whole bucket |

The trailing slash means the same as for directories: `s3://B/P/` is the prefix's contents,
`s3://B/P` is `P` itself.

These options work as they do for any copy:

- **What is copied:** `-r`, `-a`, `--exclude`, `--include`, `--filter`, `-u`, `-c`, `--size-only`,
  `-I`, `--existing`, `--ignore-existing`, `--modify-window`.
- **What is kept:** `-t`, `-p`, `-o`, `-g`, `-l`, `--numeric-ids`, `--chmod`.
- **Deleting:** `--delete`, `--delete-excluded`, `--max-delete`, `--ignore-errors`.
- **Output and pace:** `-n`, `-v`, `-i`, `--progress`, `--stats`, `--log-file`, `-q`,
  `--bwlimit`, `-z`, and `-j N` for the number of requests in flight (8 by default).

## How the tree is stored

Each file is one object, named by its path under the prefix: `/srv/photos/2024/a.jpg` copied
with `xs-rs -a /srv/photos/ s3://B/photos/` becomes the object `photos/2024/a.jpg`. You can
read, download or share the objects with any other S3 tool.

**File attributes** go in the object's metadata, under the names rclone uses, so either tool
reads the other's:

| Metadata | Holds | Example |
|---|---|---|
| `x-amz-meta-mtime` | modification time, seconds and nanoseconds since 1970 | `1577934245.123456789` |
| `x-amz-meta-mode` | file type and permission bits, in octal | `100644` (file), `120777` (symlink) |
| `x-amz-meta-uid`, `x-amz-meta-gid` | owner and group, as numbers | `1000` |
| `x-amz-meta-xs-sum` | the file's XXH3-128 checksum, with `-c` only | 32 hex digits |

**A symlink** is a small object holding the path it points to, with a symlink's mode.
Devices, FIFOs and sockets are skipped, with rsync's `skipping non-regular file` message.

**Directories** have no objects of their own: S3 has none, and the keys imply them. Their
modes and times, and empty directories, are kept in the index.

**The index** is one object, `PREFIX/.xs-rs-index`, written at the end of each run that
changed something. It holds every file's metadata and every directory's, so a later run
needs one listing and one read to know the whole tree, instead of asking for each object's
metadata separately.

- An entry is trusted only while its object's size and ETag are still the ones in the
  listing. An object that someone else changed or added is asked for its own metadata
  instead (one HEAD request each).
- If the index is lost or deleted, nothing breaks: the next run reads each object's metadata
  (slower), and writes a new index. Empty directories and directory times are lost with it.
- When only a file's attributes change (a `chmod`, or a new time on the same contents), the
  index records the change and the object is left alone, since S3 cannot change an object's
  metadata without copying it. Other tools then see the old attributes in the metadata;
  xs-rs sees the new ones.
- Downloading a part of a tree (`s3://B/photos/2024`) uses the index of the tree it is in.

**Objects other tools wrote** are fine as sources. Without xs-rs or rclone metadata, a file
gets the time it was uploaded, mode `644`, and your own user and group.

## What it costs

S3 charges per request as well as per byte. A run makes:

- one LIST request per 1,000 objects under the prefix, and one GET for the index;
- per file uploaded: one PUT, or for a file over 8 MiB, one PUT per 8 MiB part plus two;
- per file downloaded: one GET per 8 MiB;
- per object without a trusted index entry: one HEAD;
- per object deleted: one DELETE.

An unchanged tree of 100,000 files costs about 100 LIST requests and one GET.

## What you see

| Message | Why |
|---|---|
| `s3://B: no S3 credentials: set AWS_ACCESS_KEY_ID ...` | none of the credential sources above has keys (exit 10) |
| `s3://B: no such bucket: B` | the bucket does not exist, or the region or endpoint is wrong (exit 10) |
| `s3://B: access denied to bucket B ...` | the credentials may not list the bucket (exit 10) |
| `s3://B/P: no such object or prefix` | nothing to download there (exit 23) |
| `write s3://B/KEY: HTTP 403 AccessDenied: ...` | one object failed; the rest carry on and the run ends with exit 23 |
| `copying from one s3:// address to another is not supported` | both ends in object storage |
| `an s3:// address can be copied to or from local paths only` | an `s3://` address with an ssh host in the same command |
| `peer does not support hard-link preservation` (and xattrs, ACLs, `--chown`) | object storage cannot keep these, so the copy is refused before anything is written (exit 4) |

A request that fails because of the network, throttling (`SlowDown`, HTTP 503) or a server
error is tried again, up to six times with a growing wait. A connection that stops moving
for 30 seconds is dropped and the request retried on another: on some networks a connection
now and then stalls on large packets, and would otherwise hang until the kernel gives up
minutes later.

## Limits

- **Not supported:** hard links (`-H`), ACLs (`-A`), extended attributes (`-X`), devices and
  special files, `--chown`, resuming a partial file (`--partial` has no effect), the delta
  transfer (a changed file is uploaded whole), `--relative` and `--files-from`, `--journal`, `--watch`,
  `--list-only`, and `s3://` to `s3://`.
- **One bucket at a time, and only from or to your machine:** `s3://` with an ssh host is
  refused. To copy a server's files to S3, run xs-rs on that server.
- **Names** must be UTF-8, which S3 requires; other names are skipped with an error. Keys
  with an empty, `.` or `..` part (`a//b`, `a/../b`) cannot be file paths and are left alone,
  with one line saying how many.
- **A file and a directory of the same name** (the objects `x` and `x/y`) can exist in S3 but
  not on disk. A download takes the directory. An upload with `--delete` removes whichever
  the source does not have.
- **Large files** go up in 8 MiB parts, or bigger parts above 80 GB, so that no file needs
  more than 10,000. Parts waiting for a worker are held in memory: up to about twice `-j`
  parts, around 130 MiB by default.
- **Storage classes, encryption keys and tags** cannot be chosen yet: objects get the
  bucket's defaults.

## For developers

- **Where:** `rs/xs-rs/src/s3.rs` is the S3 client: Signature Version 4 on `ring`, HTTPS
  through `ureq` with rustls and the web PKI roots. `rs/xs-rs/src/transfer/objstore.rs` is the
  endpoint.
- **How it fits:** the client starts `xs-rs --server --object-store` beside itself, as it
  starts a local peer, and speaks the ordinary protocol to it. For an upload that server is
  the receiver: it compares each listing with the bucket, sends NEED for what differs, and
  turns the DATA records into PUTs and multipart uploads on a pool of workers. For a
  download it is the sender: it lists the bucket, sends it as DIR frames, and answers each
  NEED with ranged GETs. Neither the client's sender nor its receiver knows the other end is
  a bucket.
- **Features negotiated** with an object store: `CORE`, `ZSTD`, `IDMAP`, `IO_CONTROL`,
  `DIR_CHILDREN`, `COMPRESS_POLICY`, `OUTPUT`, `DIR_OUTPUT`, `FILTERS`, `PROGRESS_ACK`,
  `DELETE_AFTER` and `DRY_RUN` (`objstore::FEATURES`). The rest are refused, through the
  checks a client already makes against a server that lacks them.
- **Index format:** `XSIX1\n`, the body's length, then the body as one zstd frame: a count,
  then per path its name, kind, mode, mtime, nanoseconds, uid, gid, size, ETag, link target
  and optional checksum, in xs-wire's variable-length encoding.
- **Tests:** `rs/xs-rs/tests/object_store.rs` runs against an S3 stand-in inside the test
  process (plain HTTP, listing in pages of three, and failing requests on demand to test
  retries). `real_bucket_round_trip` runs against real S3 when asked:

  ```bash
  XS_TEST_S3_URL=s3://BUCKET/some/prefix/ cargo test -p xs-rs --test object_store -- --ignored
  ```

  It writes under that prefix and deletes what it wrote.
- **Debugging:** `XS_S3_DEBUG=1` prints each request, its answer and how long it took, on
  stderr.
