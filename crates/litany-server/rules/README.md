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
`backward` link names; the manifest records the total zone count.

One bounded exclusion is recorded in the manifest: tzdata 2026f encodes the
Canadian permanent-DST decisions for nine zone names (America/Edmonton,
America/Inuvik, America/Rainy_River, America/Vancouver, America/Winnipeg,
America/Yellowknife, Canada/Central, Canada/Mountain, Canada/Pacific) with a
final DST transition whose UTC offset equals the fixed standard-time footer.
The `tz-rs 0.7.3` decoder requires the footer record's DST flag and designation
to match the last transition and rejects those files even though their UTC
offsets agree. They are omitted from the payload and fail closed with
`rules_unavailable`; no unverified substitution or host tzdb fallback occurs.

## Provenance of the current payload

```sh
# Official IANA release archive; SHA-256 of the downloaded tarball is recorded
# in the release announcement at https://data.iana.org/time-zones/releases/.
curl -LO https://data.iana.org/time-zones/releases/tzdata2026f.tar.gz
tar xzf tzdata2026f.tar.gz
zic -d tzout africa antarctica asia australasia europe northamerica \
    southamerica etcetera backward
```

The bundle and manifest are then produced from `tzout/` with the layout above,
sorting zone names, deduplicating blobs by content, and writing the payload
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
