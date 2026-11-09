#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 2 ]; then
    echo "Usage: $0 /path/to/official.wic.zst /path/to/new-output-directory" >&2
    exit 2
fi

for tool in blkid cmp dd debugfs grep python3 readelf realpath sfdisk sha256sum zstd; do
    command -v "$tool" >/dev/null || { echo "Missing tool: $tool" >&2; exit 1; }
done

image=$(realpath "$1")
checksum="$image.sha256sum"
expected=e6715ed56aff5e794f6c3e3153af3f7a62070b3cf6eefd43bffc81a364f604bb
expected_checksum=ae4e52002cb497449610b7be2367e5b65be6f03181798a0fe25a1aa87d6c84da
[ -f "$image" ] && [ -f "$checksum" ] || { echo 'Official image or checksum is missing' >&2; exit 1; }
[ "$(sha256sum "$image" | cut -d ' ' -f 1)" = "$expected" ] || { echo 'Official image SHA-256 mismatch' >&2; exit 1; }
[ "$(sha256sum "$checksum" | cut -d ' ' -f 1)" = "$expected_checksum" ] || { echo 'Official checksum SHA-256 mismatch' >&2; exit 1; }
(cd "$(dirname "$image")" && sha256sum -c "$(basename "$checksum")")
[ ! -e "$2" ] && [ ! -L "$2" ] || { echo 'Output directory already exists' >&2; exit 1; }
mkdir -m 700 "$2"
cd "$2"

zstd -dc "$image" | dd of=official.wic bs=1M conv=sparse status=none
sfdisk --json official.wic > gpt.json
python3 - gpt.json <<'PY'
import json
import sys

table = json.load(open(sys.argv[1], encoding='utf-8'))['partitiontable']
partitions = [part for part in table['partitions'] if part.get('name') == 'rootfs_a']
if table['label'] != 'gpt' or table['sectorsize'] != 512 or len(partitions) != 1:
    raise SystemExit('Unexpected GPT or rootfs_a partition')
if partitions[0]['start'] != 163840 or partitions[0]['size'] != 4194304:
    raise SystemExit('Unexpected rootfs_a offset or length')
PY

dd if=official.wic of=rootfs-a.ext4 bs=1M skip=80 count=2048 iflag=fullblock conv=sparse status=none
[ "$(stat -c %s rootfs-a.ext4)" -eq 2147483648 ] || { echo 'Incomplete rootfs_a partition' >&2; exit 1; }
[ "$(blkid -p -o value -s TYPE rootfs-a.ext4)" = ext4 ] || { echo 'rootfs_a is not ext4' >&2; exit 1; }
mkdir rootfs
debugfs -R 'rdump / rootfs' rootfs-a.ext4 > rdump.stdout 2> rdump.stderr
if grep -Ev '^debugfs [0-9].*|^$' rdump.stderr; then
    echo 'rootfs extraction reported an error' >&2
    exit 1
fi
debugfs -R 'dump /usr/lib/libsqlite3.so.3.51.3 sqlite-original.so' rootfs-a.ext4 > dump.stdout 2> dump.stderr
if grep -Ev '^debugfs [0-9].*|^$' dump.stderr; then
    echo 'SQLite extraction reported an error' >&2
    exit 1
fi
cmp sqlite-original.so rootfs/usr/lib/libsqlite3.so.3.51.3
debugfs -R 'dump /usr/lib/ld-linux-aarch64.so.1 loader-original.so' rootfs-a.ext4 > loader.stdout 2> loader.stderr
debugfs -R 'dump /opt/robot/daemon/releases/0.18.3/bin/robotd robotd-original' rootfs-a.ext4 > robotd.stdout 2> robotd.stderr
if grep -hEv '^debugfs [0-9].*|^$' loader.stderr robotd.stderr; then
    echo 'Loader or robotd extraction reported an error' >&2
    exit 1
fi
cmp loader-original.so rootfs/usr/lib/ld-linux-aarch64.so.1
cmp robotd-original rootfs/opt/robot/daemon/releases/0.18.3/bin/robotd
sha256sum official.wic rootfs-a.ext4 sqlite-original.so loader-original.so robotd-original > checksums.sha256
cat rootfs/etc/os-release
cat checksums.sha256
readelf --dyn-syms --wide sqlite-original.so > sqlite-symbols.txt
missing=0
for symbol in sqlite3_serialize sqlite3_deserialize sqlite3_unlock_notify; do
    if grep -Eq "[[:space:]]${symbol}$" sqlite-symbols.txt; then
        echo "$symbol: present"
    else
        echo "$symbol: missing" >&2
        missing=1
    fi
done
echo 'Extracted file bytes are checked; debugfs rdump does not establish xattr or hard-link fidelity.'
exit "$missing"
