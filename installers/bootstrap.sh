#!/usr/bin/env bash
# The website inserts the reviewed version and archive hashes at build time.
# Bash must parse the whole group before it can start a partial download.
(
  set -euo pipefail
  umask 077
  export LC_ALL=C
  unset CDPATH TAR_OPTIONS
  version='@VERSION@'
  fail() { printf 'Sawyer: %s\n' "$*" >&2; exit 1; }
  [[ $# == 0 ]] || fail 'This command only installs a new copy. Do not pass arguments.'
  [[ $EUID != 0 ]] || fail 'Run as your own user, without sudo.'
  [[ $version != @* ]] || fail 'Use the published script at https://sawyer.build/install.sh.'
  os=$(uname -s)
  cpu=$(uname -m)
  case "$os/$cpu" in
    Darwin/arm64|Darwin/x86_64)
      if [[ $cpu == arm64 || $(/usr/sbin/sysctl -n hw.optional.arm64 2>/dev/null || :) == 1 ]]; then
        target=aarch64-apple-darwin
        expected='@aarch64-apple-darwin@'
      else
        target=x86_64-apple-darwin
        expected='@x86_64-apple-darwin@'
      fi ;;
    Linux/aarch64|Linux/arm64)
      target=aarch64-unknown-linux-musl
      expected='@aarch64-unknown-linux-musl@' ;;
    Linux/x86_64)
      libc=$(getconf GNU_LIBC_VERSION 2>/dev/null || :)
      if [[ $libc =~ ^glibc[[:space:]]([0-9]+)\.([0-9]+)$ ]] &&
         (( BASH_REMATCH[1] > 2 || (BASH_REMATCH[1] == 2 && BASH_REMATCH[2] >= 35) )); then
        target=x86_64-unknown-linux-gnu
        expected='@x86_64-unknown-linux-gnu@'
      else
        target=x86_64-unknown-linux-musl
        expected='@x86_64-unknown-linux-musl@'
      fi ;;
    *) fail "Unsupported platform: $os $cpu. See https://sawyer.build/download/." ;;
  esac

  # Check each ancestor before creating anything under it. Allow sticky parents such as /tmp.
  [[ ${HOME:-} == /* && $HOME != / && $HOME != */ && $HOME != *[[:cntrl:]]* ]] || fail 'Unsafe home directory.'
  if [[ $os == Darwin ]]; then
    attributes() { stat -f '%u %Lp' "$1"; }
    file_id() { stat -f '%d %i' "$1"; }
    checksum() { /usr/bin/shasum -a 256 < "$1"; }
  else
    attributes() { stat -c '%u %a' "$1"; }
    file_id() { stat -c '%d %i' "$1"; }
    checksum() { sha256sum < "$1"; }
  fi
  bin=$HOME/.local/bin
  dest=$bin/sawyer
  receipt=$bin/.sawyer-install.json
  dir=''
  IFS=/ read -r -a parts <<< "${bin#/}"
  for part in "${parts[@]}"; do
    [[ -n $part && $part != . && $part != .. ]] || fail 'Unsafe home path.'
    dir=$dir/$part
    if [[ $dir == "$HOME/.local" || $dir == "$bin" ]]; then
      if [[ ! -e $dir && ! -L $dir ]]; then mkdir "$dir"; fi
    fi
    [[ -d $dir && ! -L $dir ]] || fail "Not a safe directory: $dir"
    read -r owner mode <<< "$(attributes "$dir")"
    [[ $owner =~ ^[0-9]+$ && $mode =~ ^[0-7]+$ ]] || fail "Cannot check $dir"
    if [[ $dir == "$HOME" || $dir == "$HOME/"* ]]; then
      (( owner == EUID && (8#$mode & 0022) == 0 )) || fail "Untrusted directory: $dir"
    else
      (( (owner == 0 || owner == EUID) && ((8#$mode & 0022) == 0 || (8#$mode & 01000) != 0) )) || fail "Untrusted parent: $dir"
    fi
  done
  lock=$bin/.sawyer-install.lock
  mkdir "$lock" 2>/dev/null || fail "Cannot acquire $lock. Check for another installer."
  trap 'rm -f "$lock/archive" "$lock/sawyer" "$lock/ready" "$lock/receipt"; rmdir "$lock"' EXIT
  trap 'exit 1' HUP INT TERM
  link_id=''
  check_destination() {
    [[ ! -e $receipt && ! -L $receipt ]] || fail "Will not replace a managed installation. Check $receipt."
    if [[ -n $link_id ]]; then
      [[ -L $dest && $(stat -f '%u:%d:%i:%l' "$dest") == "$link_id" &&
         $(readlink "$dest") == "$app" && -f $app && -x $app ]] || fail 'The app link changed. Run the installer again.'
    else
      [[ ! -e $dest && ! -L $dest ]] || fail "Will not replace $dest. Check the existing installation."
    fi
  }
  if [[ $os == Darwin && -L $dest ]]; then
    # stat without -L checks the link itself, not the app's executable.
    link_id=$(stat -f '%u:%d:%i:%l' "$dest")
    app=$(readlink "$dest")
    [[ $link_id == "$EUID:"*':1' && $app != *[[:cntrl:]]* &&
       ${app#"$HOME"} =~ ^/Applications/[^/]+[.]app/Contents/MacOS/sawyer$ ]] || fail "Will not replace this link: $dest"
    check_destination
    # Standard input contains the installer. Read consent only from the controlling terminal.
    { exec 3<>/dev/tty; } 2>/dev/null || fail 'An interactive terminal is required to replace the app link.'
    printf 'Existing link: %s -> %s\n' "$dest" "$app" >&3
    printf 'The app will not change. Replace only this link with standalone Sawyer? [y/N] ' >&3
    IFS= read -r answer <&3 || fail 'Cancelled. The link was not replaced.'
    exec 3>&-
    case $answer in [Yy]|[Yy][Ee][Ss]) ;; *) fail 'Cancelled. The link was not replaced.' ;; esac
  fi
  check_destination
  archive=$lock/archive
  staged=$lock/sawyer
  printf 'Downloading Sawyer %s for %s...\n' "$version" "$target"
  curl -q -fsSL --proto '=https' --proto-redir '=https' --retry 2 --max-time 180 \
    --output "$archive" "https://github.com/javiermuniz/sawyer/releases/download/v$version/sawyer-$target.tar.gz"
  actual=$(checksum "$archive")
  [[ ${actual%% *} == "$expected" ]] || fail 'Archive checksum mismatch.'
  [[ $(tar -tzf "$archive") == sawyer ]] || fail 'Unexpected archive contents.'
  tar -xOzf "$archive" sawyer > "$staged"
  chmod 755 "$staged"
  if [[ $os == Darwin ]]; then
    /usr/bin/codesign --verify --strict --check-notarization \
      -R='anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and notarized' "$staged"
  fi
  digest=$(checksum "$staged")
  reported=$("$staged" --version </dev/null)
  [[ $reported == "sawyer $version" ]] || fail 'Unexpected executable version.'
  if [[ -n $link_id ]]; then
    # Rename on the same filesystem. Never copy through a link or unlink it before validation.
    ln "$staged" "$lock/ready"
    check_destination
    /bin/mv -fh "$lock/ready" "$dest"
  else
    check_destination
    ln "$staged" "$dest"
  fi
  [[ ! -L $dest && $dest -ef $staged && $(checksum "$dest") == "$digest" ]] || fail 'Installation changed.'
  if [[ $version =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
    read -r dev ino <<< "$(file_id "$dest")"
    if [[ $dev =~ ^[0-9]+$ && $ino =~ ^[1-9][0-9]*$ ]]; then
      dest_json=${dest//\\/\\\\}
      dest_json=${dest_json//\"/\\\"}
      printf '{"owner":"javiermuniz/sawyer:standalone:1","path":"%s","records":[{"identity":[%s,%s,"%s"],"tag":"v%s","previous":null}]}\n' \
        "$dest_json" "$dev" "$ino" "${digest%% *}" "$version" > "$lock/receipt"
      chmod 600 "$lock/receipt"
      ln "$lock/receipt" "$receipt"
    fi
  fi
  printf 'Installed %s at %s\n' "$reported" "$dest"
  if [[ $(command -v sawyer || :) != "$dest" ]]; then
    printf '%s\n' "For this terminal, run: export PATH=\"\$HOME/.local/bin:\$PATH\""
  fi
  printf '%s\n' 'Next: sawyer login' 'Source, licenses and checksums: https://sawyer.build/download/'
)
