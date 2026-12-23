#!/usr/bin/env bash
# Prepare a local (no sudo) Ubuntu LoongArch64 cross C compiler for the
# tools/oscomp/tests/*.c probes. Packages stay under /home/rc/wt/la64-cross.
# Usage: docs/evidence/experiments/setup_la64_cross.sh
set -euo pipefail
DEST=${LA64_CROSS_DIR:-/home/rc/wt/la64-cross}
mkdir -p "$DEST/debs" "$DEST/root" "$DEST/bin"
cd "$DEST/debs"
pkgs=(
  gcc-13-loongarch64-linux-gnu cpp-13-loongarch64-linux-gnu
  gcc-13-loongarch64-linux-gnu-base libcc1-0 binutils-loongarch64-linux-gnu
  libgcc-13-dev-loong64-cross libc6-dev-loong64-cross libc6-loong64-cross
  linux-libc-dev-loong64-cross
)
for p in "${pkgs[@]}"; do
  ls -- "$p"_*.deb >/dev/null 2>&1 || apt-get download "$p"
done
for deb in ./*.deb; do dpkg-deb -x "$deb" "$DEST/root"; done
cat > "$DEST/bin/loongarch64-linux-gnu-gcc" <<EOF
#!/usr/bin/env bash
export LD_LIBRARY_PATH="$DEST/root/usr/lib/x86_64-linux-gnu\${LD_LIBRARY_PATH:+:\$LD_LIBRARY_PATH}"
exec "$DEST/root/usr/bin/loongarch64-linux-gnu-gcc-13" "\$@"
EOF
chmod +x "$DEST/bin/loongarch64-linux-gnu-gcc"
echo "installed $DEST/bin/loongarch64-linux-gnu-gcc"
# Test scripts sanitize/override LD_LIBRARY_PATH in some shells; export it for GCC's
# x86 binutils subprocesses as well:
echo "Set LD_LIBRARY_PATH=$DEST/root/usr/lib/x86_64-linux-gnu and PATH=$DEST/bin:\$PATH"
