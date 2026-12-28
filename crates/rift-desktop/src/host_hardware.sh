# rift-host-info-v1
# One short-lived, read-only request. Output only OS identifiers, product
# names and total capacities. Do not forward hardware or volume identifiers.
export LC_ALL=C PATH=/usr/bin:/bin:/usr/sbin:/sbin:/usr/local/bin
exec 2>/dev/null
os=$(uname -s)
printf '%s\n' "$os"
if [ "$os" = Linux ]; then
    release=/etc/os-release
    [ -r "$release" ] || release=/usr/lib/os-release
    awk '/^(ID|ID_LIKE)=/ {print}' "$release"
fi
if [ "$1" = login ]; then
    # One echo on the established route, before any hardware commands run.
    printf 'rift-ready\n'
    IFS= read -r request && [ "$request" = info ] || exit 0
    printf 'rift-ack\n'
fi
printf 'rift-hardware\n'
case "$os" in
    Linux)
        cpu=$(awk -F ': *' '/^model name[ \t]*:|^Hardware[ \t]*:/ {print $2;exit}' /proc/cpuinfo)
        if [ -z "$cpu" ]; then cpu=$(lscpu | awk -F ': *' '/^Model name:/ {print $2;exit}'); fi
        if [ -n "$cpu" ]; then printf 'cpu %s\n' "$cpu"; fi
        awk '/^MemTotal:/ {printf "ram %.0f\n", $2*1024}' /proc/meminfo
        # systemd may expose DIMM metadata without requiring root.
        if command -v udevadm >/dev/null; then
            udevadm info -q property -p /sys/devices/virtual/dmi/id | awk -F= '
              /^MEMORY_DEVICE_[0-9]+_SIZE=/ {size+=$2}
              /^MEMORY_DEVICE_[0-9]+_TYPE=/ && $2~/^L?P?DDR[1-9]/ {kind=$2}
              /^MEMORY_DEVICE_[0-9]+_PART_NUMBER=/ && $2!="" {part=$2}
              END {if(size>0)printf "ram %.0f\n",size
                   if(kind)print "ram-type "kind
                   if(part)print "ram-model "part}'
        fi
        if [ -d /proc/driver/nvidia/gpus ]; then
            awk -F ': *' '/^Model:/ {print "gpu " $2}' /proc/driver/nvidia/gpus/*/information | head -n 16
        elif command -v nvidia-smi >/dev/null && command -v timeout >/dev/null; then
            timeout 2 nvidia-smi --query-gpu=name --format=csv,noheader | head -n 16 | sed 's/^/gpu /'
        elif command -v lspci >/dev/null; then
            lspci | awk -F ': ' '/(VGA compatible|3D|Display) controller:/ {
                model=$NF; sub(/ \(rev [[:xdigit:]]+\)$/,"",model)
                if (match(model,/\[[^][]+\]$/)) model=substr(model,RSTART+1,RLENGTH-2)
                print "gpu " model
            }' | head -n 16
        fi
        root=$(df -Pk / | awk 'NR==2 {print $1}')
        case "$root" in
            /dev/*)
                lsblk -sbnl -o TYPE,SIZE,MODEL "$root" | awk '$1=="disk" {
                    print "bytes " $2; sub(/^[^ ]+[[:space:]]+[0-9]+[[:space:]]*/,"")
                    if(length)print "disk " $0
                    exit
                }' ;;
        esac
        df -Pk / | awk 'NR==2 && $2>0 {printf "volume %.0f\n", $2*1024}'
        ;;
    Darwin)
        printf 'cpu %s\n' "$(sysctl -n machdep.cpu.brand_string)"
        printf 'ram %s\n' "$(sysctl -n hw.memsize)"
        ioreg -r -c IOAccelerator -d 1 | awk -F ' = ' '
          /"model" = / {gsub(/"/,"",$2);print "gpu "$2}
          /"gpu-core-count" = / {print "gpu-cores "$2}' | head -n 16
        # Map the synthesized APFS root to the actual backing drive.
        drive=$(diskutil info / | awk '
          /Part of Whole:/ {disk=$NF}
          /APFS Physical Store:/ {disk=$NF;sub(/s[0-9].*$/,"",disk);exit}
          END {print disk}')
        case "$drive" in
            disk[0-9]*) diskutil info "$drive" | awk '
                /Device \/ Media Name:/ {sub(/^.*Name:[[:space:]]*/,"");print "disk " $0}
                /Disk Size:/ {if(match($0,/\([0-9]+ Bytes\)/))printf "bytes %s\n", substr($0,RSTART+1,RLENGTH-8)}' ;;
        esac
        ;;
esac
printf 'rift-end\n'
