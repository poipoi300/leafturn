## Environment

```json
{
  "arch": "x86_64",
  "backends": [
    "own-zip",
    "zip-crate",
    "sevenz-rust2",
    "sevenz-rust2-t2",
    "sevenz-rust2-t4",
    "sevenz-rust2-mt",
    "libarchive",
    "libarchive-cp932",
    "libarchive-8k",
    "libarchive-skip",
    "libarchive-index"
  ],
  "cpu": "AMD Ryzen 9 9950X3D 16-Core Processor",
  "crate_version": "0.1.0",
  "fixtures_mount": {
    "device": "tmpfs",
    "fs": "tmpfs",
    "options": "rw,nosuid,nodev,inode64,huge=advise,usrquota"
  },
  "kernel": "7.3.4-zen2-2-zen",
  "libarchive": "libarchive 3.8.11 zlib/1.4 liblzma/5.8.4 bz2lib/1.0.8 liblz4/1.11.1 libzstd/1.5.7 libxml2/2.15.4 openssl/4.1.0 libb2/bundled libacl/2.4.0",
  "logical_cpus": 32,
  "mem_total_kib": 96359444,
  "os": "linux",
  "seven_zip": "7-Zip 26.06 (x64) : Copyright (c) 1999-2026 Igor Pavlov : 2026-11-06"
}
```

Runs: 528 records, 0 with a non-zero exit or timeout.

## Index

| backend | fixture | entries | open ms median (min–max) | MiB read | read calls | RSS growth MiB | peak growth MiB | index MiB (self-reported) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| libarchive-cp932 | solid-128m-jpeglike | 53 | 0.1 (0.1–0.2) | 0.06 | 3 | 1.4 | 1.4 | – |
| libarchive-cp932 | solid-128m-noise | 53 | 0.1 (0.1–0.2) | 0.06 | 3 | 1.4 | 1.4 | – |
| libarchive-cp932 | solid-1g | 411 | 0.3 (0.3–0.3) | 0.07 | 3 | 1.6 | 1.6 | – |
| libarchive-cp932 | solid-1g-blocks | 411 | 0.3 (0.3–0.4) | 0.07 | 3 | 1.6 | 1.6 | – |
| libarchive-cp932 | solid-1g-highratio | 411 | 0.3 (0.3–0.3) | 0.07 | 3 | 1.6 | 1.6 | – |
| libarchive-cp932 | zip-10k | 10,000 | 22.9 (21.7–23.4) | 98.99 | 1,585 | 3.8 | 3.8 | – |
| libarchive-cp932 | zip-1m | 1,000,000 | 1,523.1 (1,511.2–1,533.7) | 129.81 | 2,079 | 253.7 | 253.7 | – |
| libarchive-cp932 | zip-4gib-offsets | 5 | 0.2 (0.1–0.2) | 0.26 | 7 | 1.3 | 1.3 | – |
| libarchive-index | zip-10k | 10,000 | 21.6 (20.9–23.4) | 98.99 | 1,585 | 3.0 | 3.0 | – |
| libarchive-index | zip-1m | 1,000,000 | 1,377.6 (1,370.3–1,388.9) | 129.81 | 2,079 | 169.1 | 169.1 | – |
| own-zip | zip-10k | 10,000 | 0.4 (0.4–0.5) | 0.79 | 13 | 0.9 | 0.9 | 0.6 |
| own-zip | zip-1m | 1,000,000 | 33.9 (33.6–34.9) | 72.54 | 1,164 | 55.6 | 55.6 | 55.3 |
| own-zip | zip-4gib-offsets | 5 | 0.0 (0.0–0.0) | 0.06 | 4 | 0.4 | 0.4 | 0.0 |
| sevenz-rust2 | solid-128m-jpeglike | 53 | 0.1 (0.1–0.1) | 0.06 | 3 | 0.5 | 0.5 | – |
| sevenz-rust2 | solid-128m-noise | 53 | 0.1 (0.0–0.1) | 0.06 | 3 | 0.6 | 0.6 | – |
| sevenz-rust2 | solid-1g | 411 | 0.2 (0.1–0.2) | 0.07 | 3 | 0.6 | 0.6 | – |
| sevenz-rust2 | solid-1g-blocks | 411 | 0.2 (0.2–0.2) | 0.07 | 3 | 0.6 | 0.6 | – |
| sevenz-rust2 | solid-1g-highratio | 411 | 0.2 (0.2–0.2) | 0.07 | 3 | 0.6 | 0.6 | – |
| sevenz-rust2-mt | solid-128m-jpeglike | 53 | 0.1 (0.1–0.1) | 0.06 | 3 | 0.5 | 0.5 | – |
| sevenz-rust2-mt | solid-128m-noise | 53 | 0.0 (0.0–0.1) | 0.06 | 3 | 0.6 | 0.6 | – |
| sevenz-rust2-mt | solid-1g | 411 | 0.2 (0.2–0.2) | 0.07 | 3 | 0.6 | 0.6 | – |
| sevenz-rust2-mt | solid-1g-blocks | 411 | 0.2 (0.1–0.2) | 0.07 | 3 | 0.6 | 0.6 | – |
| sevenz-rust2-mt | solid-1g-highratio | 411 | 0.2 (0.2–0.2) | 0.07 | 3 | 0.6 | 0.6 | – |
| zip-crate | zip-10k | 10,000 | 1.3 (1.2–1.6) | 0.79 | 15 | 2.7 | 2.7 | – |
| zip-crate | zip-1m | 1,000,000 | 182.9 (180.1–190.9) | 72.48 | 1,165 | 216.8 | 223.7 | – |
| zip-crate | zip-4gib-offsets | 5 | 0.0 (0.0–0.2) | 0.00 | 6 | 0.5 | 0.5 | – |

## First rows

| fixture | rows | ms median | bytes read | peak growth KiB |
| --- | --- | --- | --- | --- |
| zip-10k | 100 | 0.028 | 131,093 | 320 |
| zip-1m | 100 | 0.027 | 131,169 | 384 |

## Random member

| backend | fixture | samples | size verified | p50 µs | p95 µs | max µs | mean source bytes per member |
| --- | --- | --- | --- | --- | --- | --- | --- |
| libarchive-cp932 | zip-10k | 300 | 300/300 | 12,851.8 | 19,742.1 | 21,312.6 | 54,269,948 |
| own-zip | zip-10k | 300 | 300/300 | 4.5 | 28.4 | 53.7 | 10,991 |
| own-zip | zip-1m | 300 | 300/300 | 0.8 | 1.3 | 6.2 | 30 |
| zip-crate | zip-10k | 300 | 300/300 | 5.6 | 21.6 | 40.7 | 129,324 |
| zip-crate | zip-1m | 300 | 300/300 | 1.8 | 2.5 | 13.6 | 65,536 |

## Solid

| backend | fixture | depth | farthest alone ms | ten nearby ms | ten / faster alone | ten independent / alone | size verified | MiB decoded and dropped | MiB source read | peak RSS MiB | CPU s | first progress ms | max gap ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| libarchive-cp932 | solid-128m-jpeglike | 95% | 2,058 | 2,088 | 1.014 | – | True | 120 | 121 | 43 | 2.0 | 0.0 | 1.7 |
| libarchive-cp932 | solid-128m-noise | 95% | 45 | 44 | 0.991 | 9.3 | True | 120 | 123 | 43 | 0.0 | 0.0 | 1.0 |
| libarchive-cp932 | solid-1g | 25% | 1,483 | 1,488 | 1.013 | 9.5 | True | 255 | 97 | 43 | 1.5 | 0.0 | 1.6 |
| libarchive-cp932 | solid-1g | 95% | 5,585 | 5,647 | 1.011 | – | True | 970 | 368 | 43 | 5.5 | 0.0 | 1.6 |
| libarchive-cp932 | solid-1g-blocks | 25% | 1,511 | 1,503 | 1.001 | 9.3 | True | 255 | 97 | 42 | 1.5 | 0.0 | 1.6 |
| libarchive-cp932 | solid-1g-blocks | 95% | 5,625 | 5,592 | 1.005 | – | True | 970 | 368 | 43 | 5.6 | 0.0 | 1.6 |
| libarchive-cp932 | solid-1g-highratio | 95% | 329 | 326 | 1.010 | – | True | 970 | 2 | 43 | 0.3 | 0.0 | 1.1 |
| libarchive-skip | solid-128m-jpeglike | 95% | 2,051 | 2,056 | 1.003 | – | True | – | 121 | 43 | 2.0 | 0.0 | 2.0 |
| libarchive-skip | solid-1g | 25% | 1,426 | 1,420 | 0.999 | – | True | – | 97 | 42 | 1.4 | 0.0 | 2.6 |
| libarchive-skip | solid-1g | 95% | 5,349 | 5,347 | 1.002 | – | True | – | 368 | 43 | 5.3 | 0.0 | 2.5 |
| libarchive-skip | solid-1g-blocks | 25% | 43 | 395 | 9.190 | – | True | – | 3 | 19 | 0.0 | 0.0 | 1.9 |
| libarchive-skip | solid-1g-blocks | 95% | 198 | 202 | 1.030 | – | True | – | 14 | 43 | 0.2 | 0.0 | 1.9 |
| libarchive-skip | solid-1g-highratio | 95% | 103 | 108 | 1.054 | – | True | – | 2 | 43 | 0.1 | 0.0 | 4.4 |
| sevenz-rust2 | solid-128m-jpeglike | 95% | 2,821 | 2,850 | 1.010 | – | True | 120 | 121 | 42 | 2.8 | 0.0 | 1.7 |
| sevenz-rust2 | solid-128m-noise | 95% | 21 | 21 | 1.023 | 8.8 | True | 120 | 123 | 42 | 0.0 | 0.0 | 1.5 |
| sevenz-rust2 | solid-1g | 25% | 2,070 | 2,060 | 1.003 | 9.5 | True | 255 | 97 | 42 | 2.0 | 0.0 | 2.0 |
| sevenz-rust2 | solid-1g | 95% | 7,767 | 7,791 | 1.003 | – | True | 970 | 368 | 42 | 7.7 | 0.0 | 2.1 |
| sevenz-rust2 | solid-1g-blocks | 25% | 64 | 563 | 9.241 | 50.0 | True | 5 | 3 | 18 | 0.1 | 0.0 | 1.6 |
| sevenz-rust2 | solid-1g-blocks | 95% | 291 | 290 | 1.000 | – | True | 32 | 13 | 41 | 0.3 | 0.1 | 1.7 |
| sevenz-rust2 | solid-1g-highratio | 95% | 171 | 169 | 1.011 | – | True | 970 | 2 | 41 | 0.2 | 0.0 | 1.2 |
| sevenz-rust2-mt | solid-128m-jpeglike | 95% | 2,986 | 2,991 | 1.012 | – | True | 120 | 129 | 363 | 3.0 | 0.1 | 2,959.8 |
| sevenz-rust2-mt | solid-128m-noise | 95% | 58 | 57 | 0.991 | 9.4 | True | 120 | 130 | 300 | 0.1 | 0.0 | 25.0 |
| sevenz-rust2-mt | solid-1g | 25% | 1,109 | 1,103 | 0.995 | 10.0 | True | 255 | 388 | 1,959 | 8.5 | 0.1 | 982.3 |
| sevenz-rust2-mt | solid-1g | 95% | 1,145 | 1,159 | 1.012 | – | True | 970 | 388 | 1,962 | 8.6 | 0.1 | 990.7 |
| sevenz-rust2-mt | solid-1g-blocks | 25% | 523 | 1,035 | 1.998 | 9.9 | True | 5 | 24 | 146 | 0.5 | 0.0 | 516.4 |
| sevenz-rust2-mt | solid-1g-blocks | 95% | 524 | 521 | 0.994 | – | True | 32 | 24 | 148 | 0.5 | 0.1 | 518.1 |
| sevenz-rust2-mt | solid-1g-highratio | 95% | 186 | 186 | 1.002 | – | True | 970 | 2 | 1,522 | 1.1 | 0.0 | 131.2 |
| sevenz-rust2-t2 | solid-128m-jpeglike | 95% | 2,982 | 2,971 | 0.997 | – | True | 120 | 129 | 362 | 3.0 | 0.0 | 2,957.1 |
| sevenz-rust2-t2 | solid-128m-noise | 95% | 103 | 96 | 1.110 | – | True | 120 | 130 | 300 | 0.1 | 0.1 | 47.0 |
| sevenz-rust2-t2 | solid-1g | 95% | 4,203 | 4,902 | 1.166 | – | True | 970 | 388 | 756 | 8.4 | 0.1 | 995.3 |
| sevenz-rust2-t4 | solid-128m-noise | 95% | 56 | 54 | 0.995 | – | True | 120 | 130 | 300 | 0.1 | 0.1 | 25.5 |
| sevenz-rust2-t4 | solid-1g | 95% | 2,391 | 2,289 | 1.019 | – | True | 970 | 388 | 1,177 | 9.4 | 0.1 | 1,107.8 |

## Cancel

| backend | fixture | cancel after | stop via | ack ms median (min–max) | outcome | MiB decoded before stop |
| --- | --- | --- | --- | --- | --- | --- |
| libarchive-8k | solid-1g | 2500 ms | both | 0.16 (0.13–0.17) | cancelled | 436 |
| libarchive-8k | solid-1g | 2500 ms | source | 0.20 (0.19–0.24) | cancelled | 410 |
| libarchive-8k | solid-1g | 300 ms | both | 0.11 (0.10–0.13) | cancelled | 53 |
| libarchive-8k | solid-1g | 300 ms | source | 0.20 (0.13–0.33) | cancelled | 53 |
| libarchive-8k | solid-1g-highratio | 40 ms | both | 0.59 (0.32–1.50) | cancelled | 78 |
| libarchive-8k | solid-1g-highratio | 40 ms | source | 2.51 (0.50–2.92) | cancelled | 75 |
| libarchive-cp932 | solid-1g | 2500 ms | both | 0.21 (0.17–0.48) | cancelled | 438 |
| libarchive-cp932 | solid-1g | 2500 ms | source | 0.48 (0.36–0.82) | cancelled | 439 |
| libarchive-cp932 | solid-1g | 300 ms | both | 0.40 (0.33–0.48) | cancelled | 53 |
| libarchive-cp932 | solid-1g | 300 ms | source | 0.38 (0.37–1.19) | cancelled | 54 |
| libarchive-cp932 | solid-1g-highratio | 40 ms | both | 0.09 (0.08–0.24) | cancelled | 121 |
| libarchive-cp932 | solid-1g-highratio | 40 ms | source | 6.60 (6.31–6.84) | cancelled | 140 |
| libarchive-skip | solid-1g | 2500 ms | both | 3.94 (1.35–6.09) | cancelled | 0 |
| libarchive-skip | solid-1g | 2500 ms | source | 5.45 (0.98–8.96) | cancelled | 0 |
| libarchive-skip | solid-1g | 300 ms | both | 1.04 (0.19–1.97) | cancelled | 0 |
| libarchive-skip | solid-1g | 300 ms | source | 1.33 (0.63–2.36) | cancelled | 0 |
| libarchive-skip | solid-1g-highratio | 40 ms | both | 9.89 (3.60–11.26) | cancelled | 0 |
| libarchive-skip | solid-1g-highratio | 40 ms | source | 2.67 (1.96–3.07) | cancelled | 0 |
| own-zip | zip-4gib-offsets | 5 ms | source | 0.00 (0.00–0.00) | cancelled | 213 |
| sevenz-rust2 | solid-1g | 2500 ms | both | 1.07 (0.84–1.41) | cancelled | 305 |
| sevenz-rust2 | solid-1g | 2500 ms | source | 0.88 (0.69–1.53) | cancelled | 312 |
| sevenz-rust2 | solid-1g | 300 ms | both | 0.72 (0.58–0.97) | cancelled | 37 |
| sevenz-rust2 | solid-1g | 300 ms | source | 2.13 (1.00–2.54) | cancelled | 38 |
| sevenz-rust2 | solid-1g-highratio | 40 ms | both | 0.58 (0.52–0.60) | cancelled | 230 |
| sevenz-rust2 | solid-1g-highratio | 40 ms | source | 4.33 (4.20–4.77) | cancelled | 250 |
| zip-crate | zip-4gib-offsets | 5 ms | source | 0.01 (0.01–1.59) | cancelled | 120 |

## Names

| backend | fixture | entries | ordinals ascending | raw bytes match | UTF-8 label match | member bodies ok | Auto policy label match (own-zip only) | shown mismatches |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| libarchive | names-mixed | 12/12 | True | 12 | 7 | 12/12 | – | 0 |
| libarchive | names-sjis | 12/12 | True | 12 | 1 | 12/12 | – | 0 |
| libarchive-cp932 | duplicates-7z | 6/6 | True | 6 | 6 | 6/6 | – | 0 |
| libarchive-cp932 | names-7z | 12/12 | True | 12 | 12 | 12/12 | – | 0 |
| libarchive-cp932 | names-duplicates | 8/8 | True | 7 | 7 | 8/8 | – | 1 |
| libarchive-cp932 | names-mixed | 12/12 | True | 7 | 12 | 12/12 | – | 0 |
| libarchive-cp932 | names-sjis | 12/12 | True | 1 | 12 | 12/12 | – | 0 |
| libarchive-cp932 | names-utf8 | 12/12 | True | 12 | 12 | 12/12 | – | 0 |
| own-zip | names-duplicates | 8/8 | True | 8 | 8 | 8/8 | – | 0 |
| own-zip | names-mixed | 12/12 | True | 12 | 7 | 12/12 | 12 | 0 |
| own-zip | names-sjis | 12/12 | True | 12 | 1 | 12/12 | 12 | 0 |
| own-zip | names-utf8 | 12/12 | True | 12 | 12 | 12/12 | 12 | 0 |
| sevenz-rust2 | duplicates-7z | 6/6 | True | 6 | 6 | 6/6 | – | 0 |
| sevenz-rust2 | names-7z | 12/12 | True | 12 | 12 | 12/12 | – | 0 |
| sevenz-rust2-mt | duplicates-7z | 6/6 | True | 6 | 6 | 6/6 | – | 0 |
| sevenz-rust2-mt | names-7z | 12/12 | True | 12 | 12 | 12/12 | – | 0 |
| zip-crate | names-duplicates | 6/8 | True | 1 | 1 | 0/6 | – | 5 |
| zip-crate | names-mixed | 12/12 | True | 12 | 7 | 12/12 | – | 0 |
| zip-crate | names-sjis | 12/12 | True | 12 | 1 | 12/12 | – | 0 |
| zip-crate | names-utf8 | 12/12 | True | 12 | 12 | 12/12 | – | 0 |

## Name mismatches

- `libarchive-cp932` on `names-duplicates`: entry 3 is `dir/page.png` (hex `6469722f706167652e706e67`), expected `dir\page.png`
- `zip-crate` on `names-duplicates`: entry 1 is `dir/page.png` (hex `6469722f706167652e706e67`), expected `page.png`

## Directory order

| backend | entries | follows directory order | follows data order |
| --- | --- | --- | --- |
| libarchive-cp932 | 40 | False | True |
| own-zip | 40 | True | False |
| zip-crate | 40 | True | False |

## Nested

| backend | member | mode | depth | stored MiB | total ms | outer MiB read | peak growth MiB |
| --- | --- | --- | --- | --- | --- | --- | --- |
| libarchive-cp932 | volumes/vol1.7z | spool | 3% | 15.9 | 11.8 | 15.9 | 2.0 |
| libarchive-cp932 | volumes/vol1.rar | spool | 50% | 0.0 | 0.3 | 0.0 | 1.3 |
| libarchive-cp932 | volumes/vol1.7z | spool | 90% | 15.9 | 215.6 | 15.9 | 9.3 |
| libarchive-cp932 | volumes/vol1.7z | window | 3% | 15.9 | 7.6 | 0.6 | 2.0 |
| libarchive-cp932 | volumes/vol1.rar | window | 50% | 0.0 | 0.3 | 0.0 | 1.2 |
| libarchive-cp932 | volumes/vol1.7z | window | 90% | 15.9 | 214.3 | 14.4 | 9.2 |
| libarchive-cp932 | volumes/vol3.7z | spool | 90% | 15.9 | 245.0 | 15.9 | 9.4 |
| own-zip | volumes/vol2.zip | window | 90% | 25.0 | 0.1 | 0.3 | 0.1 |
| sevenz-rust2 | volumes/vol1.7z | spool | 3% | 15.9 | 14.2 | 15.9 | 0.7 |
| sevenz-rust2 | volumes/vol1.7z | spool | 90% | 15.9 | 307.5 | 15.9 | 7.3 |
| sevenz-rust2 | volumes/vol1.7z | window | 3% | 15.9 | 10.4 | 0.6 | 1.0 |
| sevenz-rust2 | volumes/vol1.7z | window | 90% | 15.9 | 299.8 | 14.3 | 7.8 |
| sevenz-rust2 | volumes/vol3.7z | spool | 90% | 15.9 | 333.4 | 15.9 | 8.0 |
| zip-crate | volumes/vol2.zip | window | 90% | 25.0 | 0.7 | 6.5 | 0.3 |

## Damaged and foreign archives

| file | libarchive-cp932 | own-zip | sevenz-rust2 | zip-crate |
| --- | --- | --- | --- | --- |
| count-bomb.zip | read | corrupt | – | corrupt |
| data-flip.zip | corrupt | corrupt | – | corrupt |
| directory-cut.zip | read | corrupt | – | corrupt |
| directory-offset-bad.zip | read | corrupt | – | corrupt |
| empty.7z | read (0 entries) | – | corrupt | – |
| empty.zip | read (0 entries) | unsupported | – | corrupt |
| encrypted/aes256.zip | unsupported | unsupported | – | unsupported |
| encrypted/data.7z | unsupported | – | unsupported | – |
| encrypted/headers.7z | unsupported | – | unsupported | – |
| encrypted/zipcrypto.zip | unsupported | unsupported | – | unsupported |
| eocd-cut.zip | read | corrupt | – | corrupt |
| half.zip | corrupt | corrupt | – | corrupt |
| header-cut.7z | corrupt | – | corrupt | – |
| header-flip.7z | corrupt | – | corrupt | – |
| healthy.7z | read | – | read | – |
| healthy.zip | read | read | – | read |
| local-offset-bad.zip | corrupt | corrupt | – | PARTIAL |
| name-length-bomb.zip | corrupt | corrupt | – | corrupt |
| packed-flip.7z | corrupt | – | other | – |
| rar/test_read_format_rar.rar | read | – | unsupported | corrupt |
| rar/test_read_format_rar4_encrypted.rar | corrupt | – | unsupported | corrupt |
| rar/test_read_format_rar4_solid_encrypted.rar | corrupt | – | unsupported | corrupt |
| rar/test_read_format_rar5_blake2.rar | read | – | unsupported | corrupt |
| rar/test_read_format_rar5_compressed.rar | read | – | unsupported | corrupt |
| rar/test_read_format_rar5_encrypted.rar | unsupported | – | unsupported | corrupt |
| rar/test_read_format_rar5_encrypted_filenames.rar | unsupported | – | unsupported | corrupt |
| rar/test_read_format_rar5_multiple_files.rar | read | – | unsupported | corrupt |
| rar/test_read_format_rar5_multiple_files_solid.rar | read | – | unsupported | corrupt |
| rar/test_read_format_rar5_solid.rar | read | – | unsupported | corrupt |
| rar/test_read_format_rar5_stored.rar | read | – | unsupported | corrupt |
| rar/test_read_format_rar5_stored_manyfiles.rar | read | – | unsupported | corrupt |
| rar/test_read_format_rar5_unicode.rar | read | – | unsupported | corrupt |
| rar/test_read_format_rar_noeof.rar | read | – | unsupported | corrupt |
| rar/test_read_format_rar_unicode.rar | read | – | unsupported | corrupt |
| rar/test_read_format_rar_windows.rar | read | – | unsupported | corrupt |
| signature-cut.7z | corrupt | – | corrupt | – |
| signature-flip.zip | corrupt | corrupt | – | corrupt |
| size-bomb.zip | read | corrupt | – | corrupt |
| start-header-crc.7z | corrupt | – | corrupt | – |
| tail-cut.7z | corrupt | – | corrupt | – |

## corpus 

```json
{
 "args": [],
 "cases": 70,
 "native_oracle_pending": {
  "agree_with_prediction_using_natural": 7,
  "total": 11
 },
 "natural_oracle_pending": {
  "agree_with_prediction": 18,
  "disagree": [
   "case-same-letter-tie-break",
   "case-words-tie-break",
   "case-accented-letter",
   "symbols-class-order",
   "symbols-explorer-probe",
   "astral-against-bmp-ligature"
  ],
  "total": 24
 },
 "natural_source_derived": {
  "failing": [],
  "hold": 35,
  "total": 35
 },
 "scenario": "corpus"
}
```

## sort zip-10k

```json
{
 "args": [
  "zip-10k"
 ],
 "entries": 10000,
 "first_sorted": "vol_0000/ch_000/page_00000.jpg",
 "head_distinct": 1000,
 "input": "seeded shuffle",
 "peak_growth_kib": 112,
 "scenario": "sort",
 "sort_ms": 16.064548000000002,
 "sorted": true
}
```

## sort zip-1m

```json
{
 "args": [
  "zip-1m"
 ],
 "entries": 1000000,
 "first_sorted": "vol_0000/ch_000/page_00000.jpg",
 "head_distinct": 1000,
 "input": "seeded shuffle",
 "peak_growth_kib": 3248,
 "scenario": "sort",
 "sort_ms": 2792.8493630000003,
 "sorted": true
}
```
