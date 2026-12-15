#!/bin/sh
set -eu
umask 077

base='/Library/Application Support/local.macmirror.desktop'
job='/Library/LaunchAgents/local.macmirror.desktop.boot.plist'
app='/Applications/Mac Mirror.app'
requirement='identifier "local.macmirror.desktop" and certificate leaf = H"33981D2D837FE1E25AE1AEB1AE5E76E70A3269BA"'

if [ -L "$base" ] || { [ -e "$base" ] && [ "$(/usr/bin/stat -f '%u:%Lp' "$base")" != '0:755' ]; }; then
  echo 'The login helper directory is not secure.' >&2
  exit 1
fi

if [ "$1" = disable ]; then
  /bin/rm -f "$job" "$base/pairing.key" "$base/port" "$base/version"
  /bin/rm -rf "$base/Mac Mirror.app"
  /bin/rmdir "$base" 2>/dev/null || true
  exit 0
fi

[ "$1" = enable ]
[ "$2" -gt 0 ] && [ "$2" -le 65535 ] || exit 1
[ ! -L "$app" ] && /usr/bin/codesign --verify --strict --deep -R "=$requirement" "$app" || {
  echo 'Install the signed Mac Mirror release in Applications.' >&2
  exit 1
}
if [ ! -d "$base" ]; then
  /usr/bin/install -d -o root -g wheel -m 755 "$base"
  /bin/chmod 755 "$base"
fi
stage=$(/usr/bin/mktemp -d "$base/install.XXXXXXXX")
restore=0
cleanup() {
  if [ "$restore" = 1 ]; then
    /bin/rm -rf "$base/Mac Mirror.app"
    if [ -d "$stage/previous.app" ]; then
      /bin/mv "$stage/previous.app" "$base/Mac Mirror.app"
    fi
    for file in port version pairing.key; do
      if [ -f "$stage/old.$file" ]; then
        /bin/mv -f "$stage/old.$file" "$base/$file"
      else
        /bin/rm -f "$base/$file"
      fi
    done
  fi
  /bin/rm -rf "$stage"
}
trap cleanup EXIT
copy="$stage/Mac Mirror.app"
/usr/bin/ditto --noacl "$app" "$copy"
/usr/sbin/chown -Rh root:wheel "$copy"
/bin/chmod -R go-w "$copy"
/usr/bin/codesign --verify --strict --deep -R "=$requirement" "$copy"
[ -x "$copy/Contents/MacOS/mac-mirror" ]
plist="$copy/Contents/Resources/local.macmirror.desktop.boot.plist"
/usr/bin/plutil -lint "$plist" >/dev/null
/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$copy/Contents/Info.plist" > "$stage/version"
printf '%s\n' "$2" > "$stage/port"
if [ ! -f "$base/pairing.key" ] || [ ! -f "$job" ]; then
  /usr/bin/openssl rand -hex 16 > "$stage/pairing.key"
fi

for file in port version pairing.key; do
  if [ -f "$base/$file" ]; then
    /bin/cp -p "$base/$file" "$stage/old.$file"
  fi
done
if [ -d "$base/Mac Mirror.app" ]; then
  /bin/mv "$base/Mac Mirror.app" "$stage/previous.app"
fi
restore=1
/bin/mv "$copy" "$base/Mac Mirror.app"
/usr/bin/install -o root -g wheel -m 644 "$stage/port" "$base/port"
/usr/bin/install -o root -g wheel -m 644 "$stage/version" "$base/version"
if [ -f "$stage/pairing.key" ]; then
  /usr/bin/install -o root -g wheel -m 600 "$stage/pairing.key" "$base/pairing.key"
fi
/usr/bin/install -S -o root -g wheel -m 644 "$base/Mac Mirror.app/Contents/Resources/local.macmirror.desktop.boot.plist" "$job"
restore=0
if [ -f "$stage/pairing.key" ]; then
  /bin/cat "$stage/pairing.key"
fi
