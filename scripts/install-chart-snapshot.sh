#!/bin/sh
# Run `app-intel chart-snapshot` once a day at 09:30 local time through a
# macOS LaunchAgent. A Mac that is asleep at 09:30 runs it on wake.
#   sh scripts/install-chart-snapshot.sh            install or refresh
#   sh scripts/install-chart-snapshot.sh --remove   uninstall
set -eu

label=com.app-intel.chart-snapshot
plist="$HOME/Library/LaunchAgents/$label.plist"
log="$HOME/Library/Logs/app-intel-chart-snapshot.log"
domain="gui/$(id -u)"

launchctl bootout "$domain/$label" 2>/dev/null || true
if [ "${1:-}" = "--remove" ]; then
    rm -f "$plist"
    echo "removed $label"
    exit 0
fi

bin=$(command -v app-intel || true)
if [ -z "$bin" ]; then
    echo "app-intel is not on PATH; run: cargo install --path ." >&2
    exit 1
fi

mkdir -p "$HOME/Library/LaunchAgents" "$HOME/Library/Logs"
cat > "$plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>$label</string>
    <key>ProgramArguments</key>
    <array>
        <string>$bin</string>
        <string>chart-snapshot</string>
    </array>
    <key>StartCalendarInterval</key>
    <dict>
        <key>Hour</key><integer>9</integer>
        <key>Minute</key><integer>30</integer>
    </dict>
    <key>StandardOutPath</key><string>$log</string>
    <key>StandardErrorPath</key><string>$log</string>
</dict>
</plist>
EOF
plutil -lint "$plist" >/dev/null
launchctl bootstrap "$domain" "$plist"
echo "installed $label: daily at 09:30, log $log"
