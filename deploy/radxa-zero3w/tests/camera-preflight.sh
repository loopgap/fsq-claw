#!/bin/sh
# Real V4L2 camera preflight for the Radxa test image (UVC or MIPI CSI).
# Exit 0 = camera captured; 2 = no camera device/enabled overlay.
set -eu

printf '%s\n' '== kernel =='
uname -a
if [ -r "/boot/config-$(uname -r)" ]; then
    grep -E 'CONFIG_USB_VIDEO_CLASS|CONFIG_MEDIA_USB_SUPPORT|CONFIG_VIDEO_V4L2' \
        "/boot/config-$(uname -r)" || true
fi
printf '%s\n' '== usb =='
if command -v lsusb >/dev/null 2>&1; then lsusb || true; fi
printf '%s\n' '== devices =='
if ! command -v v4l2-ctl >/dev/null 2>&1; then
    echo 'v4l2-ctl is missing' >&2
    exit 1
fi
v4l2-ctl --list-devices 2>&1 || true

set -- /dev/video*
if [ ! -e "$1" ]; then
    echo 'NO_CAMERA: /dev/video* is absent; attach/enable the camera and rerun' >&2
    exit 2
fi

for dev in "$@"; do
    echo "== $dev formats =="
    v4l2-ctl --device "$dev" --list-formats-ext 2>&1 || true
done

capture_dev=/dev/video0
[ -e "$capture_dev" ] || capture_dev=$1
# IMX219 auto exposure converges too dark indoors. Use fixed sensor exposure
# and a moderate digital gain for repeatable captures.
if v4l2-ctl --device "$capture_dev" -c exposure=4095,gain=8192 >/dev/null 2>&1; then
    echo 'EXPOSURE=4095:8192'
else
    echo 'EXPOSURE=auto'
fi
out=/tmp/fsq-camera-$(date +%s).raw
rm -f "$out"
echo "== capture 30 frames from $capture_dev =="
if ! timeout 45 v4l2-ctl --device "$capture_dev" --stream-mmap --stream-count=30 --stream-to="$out" 2>&1; then
    echo 'V4L2_CAPTURE_FAILED' >&2
    rm -f "$out"
    exit 1
fi
size=$(stat -c '%s' "$out")
echo "captured_bytes=$size path=$out"
rm -f "$out"

if command -v gst-launch-1.0 >/dev/null 2>&1; then
    echo '== gstreamer 30 buffers =='
    timeout 45 gst-launch-1.0 -q v4l2src device="$capture_dev" extra-controls="controls,exposure=4095,gain=8192" num-buffers=30 ! fakesink 2>&1 || {
        echo 'GSTREAMER_CAPTURE_FAILED' >&2
        exit 1
    }
fi

echo '== thermal/memory =='
cat /sys/class/thermal/thermal_zone0/temp 2>/dev/null || true
free -m || true
echo 'CAMERA_PREFLIGHT_PASS'
