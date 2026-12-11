#!/usr/bin/env bash
set -euo pipefail

ORIG_PWD="$(pwd)"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

APP_DIR="NeoText.app"
ICON_PNG="assets/icon.png"
ENTITLEMENTS_PLIST="entitlements.plist"

UNIVERSAL=0
MAKE_ZIP=0
ZIP_PATH=""
VERSION_OVERRIDE=""
CODESIGN_IDENTITY="${CODESIGN_IDENTITY:--}"
TMP_ICONS=""

usage() {
    cat <<'EOF'
Usage: ./bundle.sh [options]

Build and sign NeoText.app. With no options, performs a fast local
single-architecture release build and ad-hoc signs NeoText.app.

Options:
  --universal               Build arm64 + x86_64 binaries and merge with lipo
  --zip [output_path]       Package NeoText.app via ditto and print SHA-256
                            (default: NeoText-<version>-<arch|universal>.zip)
  --version <version>       Override CFBundleShortVersionString and CFBundleVersion
                            in NeoText.app (leading 'v' is stripped; leaves Info.plist untouched)
  --sign-identity <id>      Codesign identity (default: $CODESIGN_IDENTITY or '-')
  -h, --help                Show this help message
EOF
}

cleanup() {
    if [[ -n "$TMP_ICONS" && -d "$TMP_ICONS" ]]; then
        rm -rf "$TMP_ICONS"
    fi
}
trap cleanup EXIT INT TERM

while [[ $# -gt 0 ]]; do
    case "$1" in
        --universal)
            UNIVERSAL=1
            shift
            ;;
        --zip)
            MAKE_ZIP=1
            if [[ $# -ge 2 && "$2" != -* ]]; then
                ZIP_PATH="$2"
                shift 2
            else
                shift
            fi
            ;;
        --zip=*)
            MAKE_ZIP=1
            ZIP_PATH="${1#*=}"
            shift
            ;;
        --version)
            if [[ $# -lt 2 ]]; then
                echo "Error: --version requires a value." >&2
                exit 1
            fi
            VERSION_OVERRIDE="${2#v}"
            if [[ -z "$VERSION_OVERRIDE" ]]; then
                echo "Error: --version requires a value." >&2
                exit 1
            fi
            shift 2
            ;;
        --version=*)
            VERSION_OVERRIDE="${1#*=}"
            VERSION_OVERRIDE="${VERSION_OVERRIDE#v}"
            if [[ -z "$VERSION_OVERRIDE" ]]; then
                echo "Error: --version requires a value." >&2
                exit 1
            fi
            shift
            ;;
        --sign-identity)
            if [[ $# -lt 2 || -z "$2" ]]; then
                echo "Error: --sign-identity requires a value." >&2
                exit 1
            fi
            CODESIGN_IDENTITY="$2"
            shift 2
            ;;
        --sign-identity=*)
            CODESIGN_IDENTITY="${1#*=}"
            if [[ -z "$CODESIGN_IDENTITY" ]]; then
                echo "Error: --sign-identity requires a value." >&2
                exit 1
            fi
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Error: Unknown option '$1'" >&2
            echo >&2
            usage >&2
            exit 1
            ;;
    esac
done

if [[ -n "$VERSION_OVERRIDE" ]] && { [[ ! "$VERSION_OVERRIDE" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$ ]] || [[ "$VERSION_OVERRIDE" == *".."* ]]; }; then
    echo "Error: Invalid version '$VERSION_OVERRIDE'." >&2
    exit 1
fi

if [[ -n "$ZIP_PATH" && "$ZIP_PATH" != /* ]]; then
    ZIP_PATH="$ORIG_PWD/$ZIP_PATH"
fi

cd "$SCRIPT_DIR"

if [[ -n "$VERSION_OVERRIDE" ]]; then
    VERSION="$VERSION_OVERRIDE"
else
    VERSION="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' Info.plist 2>/dev/null || echo '0.1.0')"
fi

TARGET_DIR="${CARGO_TARGET_DIR:-target}"

if [[ "$UNIVERSAL" -eq 1 ]]; then
    if ! command -v lipo >/dev/null 2>&1; then
        echo "Error: 'lipo' not found. Install Xcode Command Line Tools (xcode-select --install)." >&2
        exit 1
    fi
    if command -v rustup >/dev/null 2>&1; then
        INSTALLED_TARGETS="$(rustup target list --installed)"
        MISSING_TARGETS=()
        for target in aarch64-apple-darwin x86_64-apple-darwin; do
            if ! grep -qx "$target" <<< "$INSTALLED_TARGETS"; then
                MISSING_TARGETS+=("$target")
            fi
        done
        if [[ ${#MISSING_TARGETS[@]} -gt 0 ]]; then
            echo "Error: Missing Rust target(s): ${MISSING_TARGETS[*]}" >&2
            echo "Install them with: rustup target add ${MISSING_TARGETS[*]}" >&2
            exit 1
        fi
    fi

    cargo build --release --locked --target aarch64-apple-darwin
    cargo build --release --locked --target x86_64-apple-darwin
else
    cargo build --release --locked
fi

GENERATED_ICNS=""
if [[ -f "$ICON_PNG" ]]; then
    TMP_ICONS="$(mktemp -d "${TMPDIR:-/tmp}/neotext_icons.XXXXXX")"
    GENERATED_ICNS="$TMP_ICONS/AppIcon.icns"

    sips -z 32 32     -s format png "$ICON_PNG" --out "$TMP_ICONS/32.png"   >/dev/null
    sips -z 64 64     -s format png "$ICON_PNG" --out "$TMP_ICONS/64.png"   >/dev/null
    sips -z 128 128   -s format png "$ICON_PNG" --out "$TMP_ICONS/128.png"  >/dev/null
    sips -z 256 256   -s format png "$ICON_PNG" --out "$TMP_ICONS/256.png"  >/dev/null
    sips -z 512 512   -s format png "$ICON_PNG" --out "$TMP_ICONS/512.png"  >/dev/null
    sips -z 1024 1024 -s format png "$ICON_PNG" --out "$TMP_ICONS/1024.png" >/dev/null

    python3 - "$ICON_PNG" "$TMP_ICONS" "$GENERATED_ICNS" <<'PY'
import pathlib, struct, sys, zlib

icon_png = pathlib.Path(sys.argv[1])
src_dir = pathlib.Path(sys.argv[2])
out_path = pathlib.Path(sys.argv[3])

def read_unfiltered_rgba(path: pathlib.Path):
    raw = path.read_bytes()
    if len(raw) < 8 or raw[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError(f"{path}: invalid PNG signature")
    pos = 8
    w = h = 0
    saw_ihdr = False
    idat = bytearray()
    while pos < len(raw):
        if pos + 12 > len(raw):
            raise ValueError(f"{path}: truncated PNG chunk header")
        ln, tag = struct.unpack_from(">I4s", raw, pos)
        if pos + 12 + ln > len(raw):
            raise ValueError(f"{path}: truncated PNG chunk payload for {tag!r}")
        payload = raw[pos + 8:pos + 8 + ln]
        if tag == b"IHDR":
            if ln < 13:
                raise ValueError(f"{path}: truncated IHDR chunk")
            w, h, bit_depth, color_type, compression, filter_method, interlace = struct.unpack_from(">IIBBBBB", payload, 0)
            if bit_depth != 8 or color_type != 6 or compression != 0 or filter_method != 0 or interlace != 0:
                raise ValueError(
                    f"{path}: expected 8-bit non-interlaced RGBA PNG "
                    f"(got bit_depth={bit_depth}, color_type={color_type}, interlace={interlace})"
                )
            if w != h or w < 32 or w % 32 != 0:
                raise ValueError(f"{path}: expected square PNG with side >= 32 divisible by 32 (got {w}x{h})")
            saw_ihdr = True
        elif tag == b"IDAT":
            idat.extend(payload)
        pos += 12 + ln
    if not saw_ihdr:
        raise ValueError(f"{path}: missing IHDR chunk")
    decompressed = zlib.decompress(bytes(idat))
    stride = w * 4
    expected_len = h * (stride + 1)
    if len(decompressed) != expected_len:
        raise ValueError(f"{path}: unexpected decompressed PNG size ({len(decompressed)} != {expected_len})")
    out = bytearray(w * h * 4)
    prev = bytearray(stride)
    for y in range(h):
        ftype = decompressed[y * (stride + 1)]
        row = bytearray(decompressed[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        if ftype == 1:
            for i in range(4, stride):
                row[i] = (row[i] + row[i - 4]) & 0xff
        elif ftype == 2:
            for i in range(stride):
                row[i] = (row[i] + prev[i]) & 0xff
        elif ftype == 3:
            for i in range(stride):
                left = row[i - 4] if i >= 4 else 0
                row[i] = (row[i] + ((left + prev[i]) >> 1)) & 0xff
        elif ftype == 4:
            for i in range(stride):
                a = row[i - 4] if i >= 4 else 0
                b = prev[i]
                c = prev[i - 4] if i >= 4 else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                row[i] = (row[i] + pr) & 0xff
        elif ftype != 0:
            raise ValueError(f"{path}: unsupported PNG filter type {ftype}")
        out[y * stride:(y + 1) * stride] = row
        prev = row
    return w, h, out

def downsample_area(w, h, rgba, target):
    scale = w // target
    count = scale * scale
    out = bytearray(target * target * 4)
    for ty in range(target):
        for tx in range(target):
            sa = sr = sg = sb = 0
            for dy in range(scale):
                sy = ty * scale + dy
                for dx in range(scale):
                    sx = tx * scale + dx
                    i = (sy * w + sx) * 4
                    a = rgba[i + 3]
                    sa += a
                    sr += rgba[i] * a
                    sg += rgba[i + 1] * a
                    sb += rgba[i + 2] * a
            di = (ty * target + tx) * 4
            if sa == 0:
                out[di:di + 4] = b"\x00\x00\x00\x00"
            else:
                out[di] = min(255, sr // sa)
                out[di + 1] = min(255, sg // sa)
                out[di + 2] = min(255, sb // sa)
                out[di + 3] = min(255, sa // count)
    return out

def packbits_encode(plane: bytes) -> bytes:
    # Uncompressed PackBits literal blocks (max 128 bytes per block)
    out = bytearray()
    for i in range(0, len(plane), 128):
        blk = plane[i:i + 128]
        out.append(len(blk) - 1)
        out.extend(blk)
    return bytes(out)

def make_argb_chunk(size: int, rgba: bytes) -> bytes:
    a_plane = rgba[3::4]
    r_plane = rgba[0::4]
    g_plane = rgba[1::4]
    b_plane = rgba[2::4]
    return b"ARGB" + packbits_encode(a_plane + r_plane + g_plane + b_plane)

w, h, base_rgba = read_unfiltered_rgba(icon_png)
argb_16 = make_argb_chunk(16, downsample_area(w, h, base_rgba, 16))
argb_32 = make_argb_chunk(32, downsample_area(w, h, base_rgba, 32))

chunks = bytearray()
for tag, payload in [(b"ic04", argb_16), (b"ic05", argb_32)]:
    chunks.extend(struct.pack(">4sI", tag, 8 + len(payload)))
    chunks.extend(payload)

png_entries = [
    (b"ic11", "32.png"),
    (b"ic12", "64.png"),
    (b"ic07", "128.png"),
    (b"ic13", "256.png"),
    (b"ic08", "256.png"),
    (b"ic14", "512.png"),
    (b"ic09", "512.png"),
    (b"ic10", "1024.png"),
]
for tag, filename in png_entries:
    payload = (src_dir / filename).read_bytes()
    chunks.extend(struct.pack(">4sI", tag, 8 + len(payload)))
    chunks.extend(payload)

out_path.write_bytes(struct.pack(">4sI", b"icns", 8 + len(chunks)) + chunks)
PY
fi

rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

if [[ "$UNIVERSAL" -eq 1 ]]; then
    lipo -create \
        "$TARGET_DIR/aarch64-apple-darwin/release/neotext" \
        "$TARGET_DIR/x86_64-apple-darwin/release/neotext" \
        -output "$APP_DIR/Contents/MacOS/neotext"
    chmod +x "$APP_DIR/Contents/MacOS/neotext"
else
    cp "$TARGET_DIR/release/neotext" "$APP_DIR/Contents/MacOS/neotext"
fi

cp Info.plist "$APP_DIR/Contents/Info.plist"
if [[ -n "$VERSION_OVERRIDE" ]]; then
    /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" "$APP_DIR/Contents/Info.plist"
    /usr/libexec/PlistBuddy -c "Set :CFBundleVersion $VERSION" "$APP_DIR/Contents/Info.plist"
fi

if [[ -n "$GENERATED_ICNS" && -f "$GENERATED_ICNS" ]]; then
    cp "$GENERATED_ICNS" "$APP_DIR/Contents/Resources/AppIcon.icns"
fi

xattr -cr "$APP_DIR"

if [[ "$CODESIGN_IDENTITY" == "-" ]]; then
    codesign --force --sign - "$APP_DIR"
else
    codesign --force --options runtime --timestamp --entitlements "$SCRIPT_DIR/$ENTITLEMENTS_PLIST" --sign "$CODESIGN_IDENTITY" "$APP_DIR"
fi
codesign --verify --deep --strict "$APP_DIR"

echo "Built $APP_DIR"

if [[ "$MAKE_ZIP" -eq 1 ]]; then
    if [[ -z "$ZIP_PATH" ]]; then
        if [[ "$UNIVERSAL" -eq 1 ]]; then
            ARCH_LABEL="universal"
        else
            ARCH_LABEL="$(uname -m)"
        fi
        ZIP_PATH="$ORIG_PWD/NeoText-${VERSION}-${ARCH_LABEL}.zip"
    fi

    mkdir -p "$(dirname "$ZIP_PATH")"
    rm -f "$ZIP_PATH"
    ditto -c -k --keepParent "$APP_DIR" "$ZIP_PATH"

    SHA256="$(shasum -a 256 "$ZIP_PATH" | awk '{print $1}')"
    echo "Packaged $ZIP_PATH"
    echo "SHA-256: $SHA256"
fi
