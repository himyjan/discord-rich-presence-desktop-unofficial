#!/usr/bin/env bash
set -euo pipefail

version="$(awk -F '"' '/^version = / { print $2; exit }' app/Cargo.toml)"
assets="$RUNNER_TEMP/release-assets"
appdir="$RUNNER_TEMP/discord-rich-presence-desktop-unofficial.AppDir"
mkdir -p "$assets" "$appdir/usr/bin" "$appdir/usr/share/applications" \
  "$appdir/usr/share/icons/hicolor/scalable/apps" "$appdir/usr/share/doc/discord-rich-presence-desktop-unofficial"

binary="app/target/${TARGET}/release/discord-rich-presence-desktop-unofficial"
cp "$binary" "$appdir/usr/bin/discord-rich-presence-desktop-unofficial"
cp app/packaging/discord-rich-presence-desktop-unofficial.desktop "$appdir/usr/share/applications/"
cp app/packaging/discord-rich-presence-desktop-unofficial.svg "$appdir/usr/share/icons/hicolor/scalable/apps/"
cp app/README.md "$appdir/usr/share/doc/discord-rich-presence-desktop-unofficial/README.md"

for format in deb rpm; do
  config="$RUNNER_TEMP/nfpm-${format}.yaml"
  sed "s/__VERSION__/${version}/g" "app/packaging/nfpm-${format}.yaml" > "$config"
  nfpm package \
    --config "$config" \
    --packager "$format" \
    --target "$assets/discord-rich-presence-desktop-unofficial-${GITHUB_REF_NAME}-linux-x86_64.${format}"
done

linuxdeploy="$RUNNER_TEMP/linuxdeploy-x86_64.AppImage"
plugin="$RUNNER_TEMP/linuxdeploy-plugin-appimage-x86_64.AppImage"
curl --fail --location --silent --show-error --retry 3 \
  https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-x86_64.AppImage \
  --output "$linuxdeploy"
curl --fail --location --silent --show-error --retry 3 \
  https://github.com/linuxdeploy/linuxdeploy-plugin-appimage/releases/download/continuous/linuxdeploy-plugin-appimage-x86_64.AppImage \
  --output "$plugin"
chmod +x "$linuxdeploy" "$plugin"

export APPIMAGE_EXTRACT_AND_RUN=1
export LINUXDEPLOY_OUTPUT_APP_NAME=discord-rich-presence-desktop-unofficial
export LINUXDEPLOY_OUTPUT_VERSION="$version"
export LDAI_COMP=zstd
export LDAI_OUTPUT="$assets/discord-rich-presence-desktop-unofficial-${GITHUB_REF_NAME}-linux-x86_64.AppImage"
"$linuxdeploy" \
  --appdir "$appdir" \
  --executable "$appdir/usr/bin/discord-rich-presence-desktop-unofficial" \
  --desktop-file "$appdir/usr/share/applications/discord-rich-presence-desktop-unofficial.desktop" \
  --icon-file "$appdir/usr/share/icons/hicolor/scalable/apps/discord-rich-presence-desktop-unofficial.svg" \
  --output appimage
