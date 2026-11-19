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
    "libarchive-skip"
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

Runs: 560 records, 0 with a non-zero exit or timeout.

## Index

| backend | fixture | entries | open ms median (min–max) | MiB read | read calls | RSS growth MiB | peak growth MiB | index MiB (self-reported) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| libarchive-cp932 | solid-128m-jpeglike | 53 | 0.2 (0.2–0.2) | 0.06 | 3 | 1.3 | 1.3 | – |
| libarchive-cp932 | solid-128m-noise | 53 | 0.1 (0.1–0.3) | 0.06 | 3 | 1.3 | 1.3 | – |
| libarchive-cp932 | solid-1g | 411 | 0.3 (0.3–0.3) | 0.07 | 3 | 1.4 | 1.4 | – |
| libarchive-cp932 | solid-1g-blocks | 411 | 0.3 (0.3–0.3) | 0.07 | 3 | 1.4 | 1.4 | – |
| libarchive-cp932 | solid-1g-highratio | 411 | 0.3 (0.3–0.5) | 0.07 | 3 | 1.4 | 1.4 | – |
| libarchive-cp932 | zip-10k | 10,000 | 23.2 (22.5–23.5) | 98.99 | 1,585 | 3.7 | 3.7 | – |
| libarchive-cp932 | zip-1m | 1,000,000 | 1,569.2 (1,562.3–1,599.3) | 129.81 | 2,079 | 253.6 | 253.6 | – |
| libarchive-cp932 | zip-4gib-offsets | 5 | 0.2 (0.1–0.2) | 0.26 | 7 | 1.2 | 1.2 | – |
| own-zip | zip-10k | 10,000 | 0.6 (0.6–0.6) | 0.79 | 13 | 0.9 | 0.9 | 0.6 |
| own-zip | zip-1m | 1,000,000 | 38.8 (28.5–40.1) | 72.54 | 1,164 | 55.7 | 55.7 | 55.3 |
| own-zip | zip-4gib-offsets | 5 | 0.0 (0.0–0.0) | 0.06 | 4 | 0.3 | 0.3 | 0.0 |
| sevenz-rust2 | solid-128m-jpeglike | 53 | 0.1 (0.0–0.1) | 0.06 | 3 | 0.5 | 0.5 | – |
| sevenz-rust2 | solid-128m-noise | 53 | 0.1 (0.0–0.1) | 0.06 | 3 | 0.4 | 0.4 | – |
| sevenz-rust2 | solid-1g | 411 | 0.2 (0.1–0.2) | 0.07 | 3 | 0.5 | 0.5 | – |
| sevenz-rust2 | solid-1g-blocks | 411 | 0.1 (0.1–0.2) | 0.07 | 3 | 0.5 | 0.5 | – |
| sevenz-rust2 | solid-1g-highratio | 411 | 0.2 (0.1–0.2) | 0.07 | 3 | 0.5 | 0.5 | – |
| sevenz-rust2-mt | solid-128m-jpeglike | 53 | 0.1 (0.0–0.2) | 0.06 | 3 | 0.5 | 0.5 | – |
| sevenz-rust2-mt | solid-128m-noise | 53 | 0.1 (0.0–0.1) | 0.06 | 3 | 0.4 | 0.4 | – |
| sevenz-rust2-mt | solid-1g | 411 | 0.2 (0.2–0.2) | 0.07 | 3 | 0.6 | 0.6 | – |
| sevenz-rust2-mt | solid-1g-blocks | 411 | 0.2 (0.1–0.2) | 0.07 | 3 | 0.5 | 0.5 | – |
| sevenz-rust2-mt | solid-1g-highratio | 411 | 0.2 (0.1–0.2) | 0.07 | 3 | 0.5 | 0.5 | – |
| zip-crate | zip-10k | 10,000 | 1.4 (1.3–1.8) | 0.79 | 15 | 2.6 | 2.6 | – |
| zip-crate | zip-1m | 1,000,000 | 180.4 (174.0–196.1) | 72.48 | 1,165 | 216.8 | 224.0 | – |
| zip-crate | zip-4gib-offsets | 5 | 0.0 (0.0–0.0) | 0.00 | 6 | 0.4 | 0.4 | – |

## First rows

| fixture | rows | ms median | bytes read | peak growth KiB |
| --- | --- | --- | --- | --- |
| zip-10k | 100 | 0.018 | 131,093 | 320 |
| zip-1m | 100 | 0.018 | 131,169 | 320 |

## Random member

| backend | fixture | samples | size verified | p50 µs | p95 µs | max µs | mean source bytes per member |
| --- | --- | --- | --- | --- | --- | --- | --- |
| libarchive-cp932 | zip-10k | 300 | 300/300 | 12,755.9 | 19,555.5 | 20,895.6 | 54,269,948 |
| own-zip | zip-10k | 300 | 300/300 | 4.2 | 29.1 | 122.0 | 10,991 |
| own-zip | zip-1m | 300 | 300/300 | 0.6 | 1.0 | 6.2 | 30 |
| zip-crate | zip-10k | 300 | 300/300 | 6.2 | 20.7 | 41.3 | 65,536 |
| zip-crate | zip-1m | 300 | 300/300 | 0.3 | 0.5 | 10.9 | 0 |

## Solid

| backend | fixture | depth | farthest alone ms | ten nearby ms | ten / alone | ten independent / alone | bytes correct | MiB decoded and dropped | MiB source read | peak RSS MiB | CPU s | first progress ms | max gap ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| libarchive-cp932 | solid-128m-jpeglike | 95% | 2,561 | 2,271 | 0.887 | – | True | 120 | 121 | 42 | 2.5 | 0.2 | 4.0 |
| libarchive-cp932 | solid-128m-noise | 95% | 43 | 42 | 0.994 | 9.0 | True | 120 | 123 | 43 | 0.0 | 0.1 | 1.0 |
| libarchive-cp932 | solid-1g | 25% | 2,108 | 1,971 | 0.935 | 7.9 | True | 255 | 97 | 41 | 1.9 | 0.3 | 7.2 |
| libarchive-cp932 | solid-1g | 95% | 6,060 | 5,743 | 0.948 | – | True | 970 | 368 | 41 | 6.0 | 0.2 | 2.9 |
| libarchive-cp932 | solid-1g-blocks | 25% | 1,476 | 1,475 | 0.999 | 9.7 | True | 255 | 97 | 41 | 1.5 | 0.1 | 1.6 |
| libarchive-cp932 | solid-1g-blocks | 95% | 5,589 | 5,558 | 0.994 | – | True | 970 | 368 | 41 | 5.6 | 0.5 | 1.6 |
| libarchive-cp932 | solid-1g-highratio | 95% | 318 | 317 | 0.998 | – | True | 970 | 2 | 43 | 0.3 | 0.1 | 1.1 |
| libarchive-skip | solid-128m-jpeglike | 95% | 2,055 | 2,062 | 1.004 | – | True | 0 | 121 | 40 | 2.0 | 0.1 | 22.9 |
| libarchive-skip | solid-1g | 25% | 1,458 | 1,494 | 1.025 | – | True | 0 | 97 | 43 | 1.4 | 2.0 | 382.1 |
| libarchive-skip | solid-1g | 95% | 5,434 | 5,430 | 0.999 | – | True | 0 | 368 | 43 | 5.4 | 95.8 | 2,890.7 |
| libarchive-skip | solid-1g-blocks | 25% | 44 | 396 | 8.930 | – | True | 0 | 3 | 19 | 0.0 | 13.1 | 16.5 |
| libarchive-skip | solid-1g-blocks | 95% | 198 | 205 | 1.036 | – | True | 0 | 14 | 43 | 0.2 | 183.5 | 183.5 |
| libarchive-skip | solid-1g-highratio | 95% | 105 | 110 | 1.039 | – | True | 0 | 2 | 43 | 0.1 | 0.2 | 4.6 |
| sevenz-rust2 | solid-128m-jpeglike | 95% | 2,799 | 2,786 | 0.995 | – | True | 120 | 121 | 42 | 2.8 | 0.0 | 1.5 |
| sevenz-rust2 | solid-128m-noise | 95% | 21 | 20 | 0.970 | 8.4 | True | 120 | 123 | 41 | 0.0 | 0.0 | 1.5 |
| sevenz-rust2 | solid-1g | 25% | 2,062 | 2,054 | 0.996 | 9.5 | True | 255 | 97 | 39 | 2.0 | 0.0 | 2.0 |
| sevenz-rust2 | solid-1g | 95% | 7,743 | 7,755 | 1.001 | – | True | 970 | 368 | 40 | 7.7 | 0.0 | 2.0 |
| sevenz-rust2 | solid-1g-blocks | 25% | 63 | 563 | 8.900 | 50.7 | True | 5 | 3 | 16 | 0.1 | 0.0 | 1.4 |
| sevenz-rust2 | solid-1g-blocks | 95% | 286 | 285 | 0.995 | – | True | 32 | 13 | 40 | 0.3 | 0.0 | 1.8 |
| sevenz-rust2 | solid-1g-highratio | 95% | 163 | 163 | 0.999 | – | True | 970 | 2 | 42 | 0.1 | 0.0 | 1.6 |
| sevenz-rust2-mt | solid-128m-jpeglike | 95% | 3,016 | 2,999 | 0.994 | – | True | 120 | 129 | 363 | 3.0 | 19.9 | 2,989.3 |
| sevenz-rust2-mt | solid-128m-noise | 95% | 47 | 40 | 0.864 | 9.3 | True | 120 | 130 | 300 | 0.0 | 23.0 | 23.0 |
| sevenz-rust2-mt | solid-1g | 25% | 1,195 | 1,201 | 1.005 | 12.1 | True | 255 | 388 | 1,957 | 9.2 | 86.5 | 1,049.8 |
| sevenz-rust2-mt | solid-1g | 95% | 1,813 | 1,729 | 0.954 | – | True | 970 | 388 | 1,947 | 10.9 | 1.0 | 1,364.3 |
| sevenz-rust2-mt | solid-1g-blocks | 25% | 564 | 1,095 | 1.942 | 9.2 | True | 5 | 24 | 144 | 0.6 | 3.5 | 558.2 |
| sevenz-rust2-mt | solid-1g-blocks | 95% | 522 | 519 | 0.994 | – | True | 32 | 24 | 146 | 0.5 | 4.2 | 514.7 |
| sevenz-rust2-mt | solid-1g-highratio | 95% | 182 | 184 | 1.011 | – | True | 970 | 2 | 1,635 | 1.0 | 0.7 | 134.1 |
| sevenz-rust2-t2 | solid-128m-jpeglike | 95% | 3,025 | 2,994 | 0.990 | – | True | 120 | 129 | 360 | 3.1 | 18.2 | 2,998.8 |
| sevenz-rust2-t2 | solid-128m-noise | 95% | 45 | 47 | 1.051 | – | True | 120 | 130 | 300 | 0.0 | 19.2 | 19.8 |
| sevenz-rust2-t2 | solid-1g | 95% | 4,556 | 4,326 | 0.950 | – | True | 970 | 388 | 759 | 9.0 | 36.1 | 1,068.1 |
| sevenz-rust2-t4 | solid-128m-noise | 95% | 149 | 122 | 0.821 | – | True | 120 | 130 | 300 | 0.1 | 20.3 | 81.9 |
| sevenz-rust2-t4 | solid-1g | 95% | 2,263 | 2,813 | 1.243 | – | True | 970 | 388 | 1,178 | 8.8 | 65.7 | 1,093.1 |

## Cancel

| backend | fixture | cancel after | stop via | ack ms median (min–max) | outcome | MiB decoded before stop |
| --- | --- | --- | --- | --- | --- | --- |
| libarchive-8k | solid-1g | 2500 ms | both | 0.14 (0.14–0.19) | cancelled | 431 |
| libarchive-8k | solid-1g | 2500 ms | source | 0.34 (0.22–0.43) | cancelled | 433 |
| libarchive-8k | solid-1g | 300 ms | both | 0.17 (0.09–0.26) | cancelled | 53 |
| libarchive-8k | solid-1g | 300 ms | source | 0.17 (0.11–0.19) | cancelled | 53 |
| libarchive-8k | solid-1g-highratio | 40 ms | both | 0.09 (0.09–0.17) | cancelled | 120 |
| libarchive-8k | solid-1g-highratio | 40 ms | source | 1.22 (0.51–1.33) | cancelled | 125 |
| libarchive-cp932 | solid-1g | 2500 ms | both | 0.22 (0.20–0.44) | cancelled | 438 |
| libarchive-cp932 | solid-1g | 2500 ms | source | 0.41 (0.28–1.26) | cancelled | 436 |
| libarchive-cp932 | solid-1g | 300 ms | both | 0.32 (0.12–0.38) | cancelled | 54 |
| libarchive-cp932 | solid-1g | 300 ms | source | 0.47 (0.13–0.67) | cancelled | 54 |
| libarchive-cp932 | solid-1g-highratio | 40 ms | both | 0.08 (0.08–0.16) | cancelled | 120 |
| libarchive-cp932 | solid-1g-highratio | 40 ms | source | 7.30 (6.41–7.57) | cancelled | 140 |
| libarchive-skip | solid-1g | 2500 ms | both | 0.57 (0.48–0.72) | cancelled | 0 |
| libarchive-skip | solid-1g | 2500 ms | source | 1.06 (0.63–1.11) | cancelled | 0 |
| libarchive-skip | solid-1g | 300 ms | both | 0.83 (0.65–0.89) | cancelled | 0 |
| libarchive-skip | solid-1g | 300 ms | source | 0.52 (0.50–0.53) | cancelled | 0 |
| libarchive-skip | solid-1g-highratio | 40 ms | both | 3.24 (2.16–3.28) | cancelled | 0 |
| libarchive-skip | solid-1g-highratio | 40 ms | source | 1.71 (1.60–2.33) | cancelled | 0 |
| own-zip | zip-4gib-offsets | 200 ms | source | 0.00 (0.00–0.00) | finished-before-cancel | 2,560 |
| own-zip | zip-4gib-offsets | 5 ms | source | 0.01 (0.01–0.01) | cancelled | 165 |
| sevenz-rust2 | solid-1g | 2500 ms | both | 0.70 (0.64–0.70) | cancelled | 314 |
| sevenz-rust2 | solid-1g | 2500 ms | source | 1.17 (0.59–1.35) | cancelled | 314 |
| sevenz-rust2 | solid-1g | 300 ms | both | 0.63 (0.54–0.81) | cancelled | 38 |
| sevenz-rust2 | solid-1g | 300 ms | source | 0.63 (0.61–1.41) | cancelled | 38 |
| sevenz-rust2 | solid-1g-highratio | 40 ms | both | 0.61 (0.41–0.64) | cancelled | 228 |
| sevenz-rust2 | solid-1g-highratio | 40 ms | source | 4.43 (3.40–4.62) | cancelled | 250 |
| zip-crate | zip-4gib-offsets | 200 ms | source | 0.00 (0.00–0.00) | finished-before-cancel | 2,560 |
| zip-crate | zip-4gib-offsets | 5 ms | source | 0.01 (0.01–0.02) | cancelled | 162 |

## Names

| backend | fixture | entries | ordinals ascending | raw bytes match | UTF-8 label match | member size ok | Auto policy label match | shown mismatches |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| libarchive | names-mixed | 12/12 | True | 12 | 7 | 12/12 | 12 | 0 |
| libarchive | names-sjis | 12/12 | True | 12 | 1 | 12/12 | 12 | 0 |
| libarchive-cp932 | duplicates-7z | 6/6 | True | 6 | 6 | 6/6 | – | 0 |
| libarchive-cp932 | names-7z | 12/12 | True | 12 | 12 | 12/12 | – | 0 |
| libarchive-cp932 | names-duplicates | 8/8 | True | 7 | 7 | 8/8 | – | 1 |
| libarchive-cp932 | names-mixed | 12/12 | True | 7 | 12 | 12/12 | 12 | 0 |
| libarchive-cp932 | names-sjis | 12/12 | True | 1 | 12 | 12/12 | 12 | 0 |
| libarchive-cp932 | names-utf8 | 12/12 | True | 12 | 12 | 12/12 | 12 | 0 |
| own-zip | names-duplicates | 8/8 | True | 8 | 8 | 8/8 | – | 0 |
| own-zip | names-mixed | 12/12 | True | 12 | 7 | 12/12 | 12 | 0 |
| own-zip | names-sjis | 12/12 | True | 12 | 1 | 12/12 | 12 | 0 |
| own-zip | names-utf8 | 12/12 | True | 12 | 12 | 12/12 | 12 | 0 |
| sevenz-rust2 | duplicates-7z | 6/6 | True | 6 | 6 | 6/6 | – | 0 |
| sevenz-rust2 | names-7z | 12/12 | True | 12 | 12 | 12/12 | – | 0 |
| sevenz-rust2-mt | duplicates-7z | 6/6 | True | 6 | 6 | 6/6 | – | 0 |
| sevenz-rust2-mt | names-7z | 12/12 | True | 12 | 12 | 12/12 | – | 0 |
| zip-crate | names-duplicates | 6/8 | True | 1 | 1 | 6/6 | – | 5 |
| zip-crate | names-mixed | 12/12 | True | 12 | 7 | 12/12 | 12 | 0 |
| zip-crate | names-sjis | 12/12 | True | 12 | 1 | 12/12 | 12 | 0 |
| zip-crate | names-utf8 | 12/12 | True | 12 | 12 | 12/12 | 12 | 0 |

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
| libarchive-cp932 | volumes/vol1.7z | spool | 3% | 15.9 | 11.9 | 15.9 | 3.7 |
| libarchive-cp932 | volumes/vol1.7z | spool | 90% | 15.9 | 221.0 | 15.9 | 9.3 |
| libarchive-cp932 | volumes/vol1.7z | window | 3% | 15.9 | 7.7 | 0.6 | 2.1 |
| libarchive-cp932 | volumes/vol1.7z | window | 90% | 15.9 | 220.8 | 14.4 | 9.3 |
| libarchive-cp932 | volumes/vol3.7z | spool | 90% | 15.9 | 249.3 | 15.9 | 9.4 |
| own-zip | volumes/vol2.zip | window | 90% | 25.0 | 0.1 | 0.3 | 0.0 |
| sevenz-rust2 | volumes/vol1.7z | spool | 3% | 15.9 | 15.8 | 15.9 | 0.8 |
| sevenz-rust2 | volumes/vol1.7z | spool | 90% | 15.9 | 321.5 | 15.9 | 7.8 |
| sevenz-rust2 | volumes/vol1.7z | window | 3% | 15.9 | 11.1 | 0.6 | 1.1 |
| sevenz-rust2 | volumes/vol1.7z | window | 90% | 15.9 | 325.6 | 14.3 | 7.9 |
| sevenz-rust2 | volumes/vol3.7z | spool | 90% | 15.9 | 345.4 | 15.9 | 7.7 |
| zip-crate | volumes/vol2.zip | window | 90% | 25.0 | 0.7 | 6.5 | 0.3 |

## Damaged and foreign archives

| file | libarchive-cp932 | own-zip | sevenz-rust2 | zip-crate |
| --- | --- | --- | --- | --- |
| count-bomb.zip | read | corrupt | – | corrupt |
| data-flip.zip | corrupt | corrupt | – | corrupt |
| directory-cut.zip | read | unsupported | – | corrupt |
| directory-offset-bad.zip | read | corrupt | – | corrupt |
| empty.7z | read | – | corrupt | – |
| empty.zip | read | unsupported | – | corrupt |
| eocd-cut.zip | read | unsupported | – | corrupt |
| half.zip | corrupt | unsupported | – | corrupt |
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
 "peak_growth_kib": 192,
 "scenario": "sort",
 "sort_ms": 15.284298,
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
 "peak_growth_kib": 2752,
 "scenario": "sort",
 "sort_ms": 3032.632318,
 "sorted": true
}
```

