# Bundled calendar rules payload

`litany-calendar-rules-2026f.bin` is the single immutable calendar-rules payload
embedded by `crates/litany-server/src/target_calendar.rs`. It is compiled from
the official IANA `tzdata` release recorded in
`litany-calendar-rules-2026f.manifest.json`; nothing at runtime reads the host
tzdb, a clock or the network.

## Payload layout

Little-endian, deterministic:

```text
magic        16 bytes   b"LITANYCALRULES1\n"
blob count   u32        number of deduplicated TZif blobs
zone count   u32        number of zone names
blobs[]      u32 length + TZif bytes
zones[]      sorted by name: u16 name length + UTF-8 name + u32 blob index
```

`blob index` deduplicates identical TZif files (zic emits hard links for
aliases). Every compiled zone name from the release is included, including the
`backward` link names; the manifest records the total zone count (597 for the
current payload) and `excluded_zones` is empty.

## Restored Canadian permanent-DST zone names

tzdata 2026f encodes the Canadian permanent-DST decisions for nine zone names
(America/Edmonton, America/Inuvik, America/Rainy_River, America/Vancouver,
America/Winnipeg, America/Yellowknife, Canada/Central, Canada/Mountain,
Canada/Pacific) with a final DST transition whose UTC offset equals the fixed
standard-time footer. The `tz-rs 0.7.3` decoder requires the footer record's DST
flag and designation to match the last transition's type and rejects those files
even though their UTC offsets agree.

The bundle construction therefore normalizes each distinct TZif blob for those
names: the final transition is repointed at an appended standard-flagged local
time type whose designation is the fixed footer's designation (`MST`, `CST` or
`EST`) and whose UTC offset is unchanged. Transition times, every other local
time type, the footer text (`MST7`, `CST6`, `EST5`) and every UTC offset are
unchanged, so the normalization is representation-only. The nine names share
four distinct blobs: Vancouver/Canada/Pacific, Edmonton/Canada/Mountain/
Yellowknife, Winnipeg/Canada/Central/Rainy_River, and Inuvik. With this
normalization `tz-rs 0.7.3` parses all nine files and the manifest records no
excluded zones.

## Provenance of the current payload

```sh
# Official IANA release archive; SHA-256 of the downloaded tarball is recorded
# in the release announcement at https://data.iana.org/time-zones/releases/.
curl -LO https://data.iana.org/time-zones/releases/tzdata2026f.tar.gz
tar xzf tzdata2026f.tar.gz
zic -d tzout africa antarctica asia australasia europe northamerica \
    southamerica etcetera backward
```

The payload was compiled with zic 2.41 (Debian GLIBC 2.41-12+deb13u4) from the
official `tzdata2026f.tar.gz` whose SHA-256 is
`01b4a91cec5167ed48c11e8ab78f2048cead78ce94b0cafcad0ae8c5a3044d3d`. The bundle
and manifest are then produced from `tzout/` with the layout above, sorting zone
names, deduplicating blobs by content, applying the final-transition
normalization described above to the nine named zones, and writing the payload
length and SHA-256 into the manifest. The manifest's `payload_sha256` is
verified against the embedded bytes every time a resolver is constructed
(`RulesBundle::bundled`), and again explicitly in the acceptance tests.

## Supported range and boundary rule

The manifest records the supported UTC range (years 0001 through 9999) and the
derived-local-boundary rule: ambiguous local wall times resolve to the earlier
UTC candidate, and nonexistent local wall times return
`nonexistent_local_boundary`. TZif transition tables provide historical
offsets, and the IANA POSIX footer rule covers instants beyond the explicit
transition table.
