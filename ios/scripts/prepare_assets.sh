#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
MASCOTS_SRC="$REPO_ROOT/crates/dictator-hud/assets/mascots"
GEN_DIR="$REPO_ROOT/ios/Generated"
MASCOTS_DST="$GEN_DIR/Mascots.xcassets"
APPICON_ROOT="$GEN_DIR/AppIcon.xcassets"
APPICON_SET="$APPICON_ROOT/AppIcon.appiconset"
SRC_LOGO="$REPO_ROOT/docs/assets/awoo-logo.png"

rm -rf "$GEN_DIR"
mkdir -p "$MASCOTS_DST" "$APPICON_SET"

cat > "$MASCOTS_DST/Contents.json" <<'EOF'
{
  "info" : {
    "author" : "xcode",
    "version" : 1
  }
}
EOF

cat > "$APPICON_ROOT/Contents.json" <<'EOF'
{
  "info" : {
    "author" : "xcode",
    "version" : 1
  }
}
EOF

for mascot_dir in "$MASCOTS_SRC"/*; do
  [ -d "$mascot_dir" ] || continue
  mascot_name="$(basename "$mascot_dir")"
  for png_file in "$mascot_dir"/*.png; do
    [ -f "$png_file" ] || continue
    pose_name="$(basename "$png_file" .png)"
    img_name="${mascot_name}_${pose_name}"
    imageset_dir="$MASCOTS_DST/${img_name}.imageset"
    mkdir -p "$imageset_dir"
    cp "$png_file" "$imageset_dir/${img_name}.png"
    cat > "$imageset_dir/Contents.json" <<EOF
{
  "images" : [
    {
      "filename" : "${img_name}.png",
      "idiom" : "universal"
    }
  ],
  "info" : {
    "author" : "xcode",
    "version" : 1
  }
}
EOF
  done
done

if command -v sips >/dev/null 2>&1; then
  sips -z 1024 1024 "$SRC_LOGO" --out "$APPICON_SET/AppIcon.png" >/dev/null
else
  cp "$SRC_LOGO" "$APPICON_SET/AppIcon.png"
fi

cat > "$APPICON_SET/Contents.json" <<'EOF'
{
  "images" : [
    {
      "filename" : "AppIcon.png",
      "idiom" : "universal",
      "platform" : "ios",
      "size" : "1024x1024"
    }
  ],
  "info" : {
    "author" : "xcode",
    "version" : 1
  }
}
EOF

echo "Generated iOS assets in $GEN_DIR"
