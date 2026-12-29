# rift-host-info-v2
# One short-lived, read-only request. Output only OS identifiers, product
# names, memory capacity and whole-drive counts. Do not forward hardware or volume identifiers.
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
        # Count physical (socket, core) pairs, not logical CPUs or a model's advertised core count.
        cores=$(lscpu -p=socket,core | awk -F, '
            /^[0-9]+,[0-9]+$/ && !seen[$1,$2]++ {n++} END {if(n)print n}')
        if [ -z "$cores" ]; then
            cores=$(awk -F ': *' '/^physical id/ {socket=$2}
                /^core id/ && socket!="" && !seen[socket,$2]++ {n++}
                /^$/ {socket=""} END {if(n)print n}' /proc/cpuinfo)
        fi
        if [ -n "$cores" ]; then printf 'cpu-cores %s\n' "$cores"; fi
        awk '/^MemTotal:/ {printf "ram %.0f\n", $2*1024}' /proc/meminfo
        # systemd may expose DIMM metadata without requiring root.
        if command -v udevadm >/dev/null; then
            udevadm info -q property -p /sys/devices/virtual/dmi/id | awk -F= '
              /^MEMORY_DEVICE_[0-9]+_SIZE=/ {size+=$2}
              /^MEMORY_DEVICE_[0-9]+_TYPE=/ && $2~/^(LP)?DDR[1-9]/ {kind=$2}
              END {if(size>0)printf "ram %.0f\n",size
                   if(kind)print "ram-type "kind}'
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
        # Keep physical members and array levels separate. The same drive or md
        # target can appear under several parents. Never return device IDs.
        {
            if command -v lsblk >/dev/null; then
                lsblk -bnro KNAME,TYPE,SIZE,ROTA,MODEL
            else
                for disk in /sys/block/*; do
                    [ -e "$disk/device" ] && [ -r "$disk/size" ] || continue
                    read -r size < "$disk/size" || continue
                    rota=$(cat "$disk/queue/rotational") || rota=unknown
                    printf '%s disk %s %s %s\n' "$(basename "$disk")" "$((size * 512))" "$rota" "$(cat "$disk/device/model")"
                done
            fi
        } | awk '
          $2 ~ /^raid[0-9]+$/ {levels[$2]=1;next}
          $2=="disk" && $3>0 && !seen[$1]++ {
            if ($1~/^(zram|ram|loop|fd|sr|nbd|rbd|zd|drbd|dm-|md)[0-9]/ || $1~/^mmcblk[0-9]+(boot[0-9]+|rpmb)$/) next
            line=tolower($0);gsub(/\\x20/," ",line)
            if(match(line,/raid[ _-]*[0-9]+([+][01])?/)) {
              level=substr(line,RSTART,RLENGTH);gsub(/[ _-]/,"",level)
              if(level~/^raid([01456]|10|50|60|0[+]1|1[+]0)$/) levels[level]=1
              else levels["controller"]=1
              logical+=$3;next
            }
            if(line~/megaraid|logical volume|perc [hse][0-9]|raid volume/) {levels["controller"]=1;logical+=$3;next}
            if ($1~/^(vd|xvd)[a-z]/ || line~/qemu|vmware|virtual disk|virtual hd|vbox|virtio|elastic block store|persistentdisk/) {unknown++;other+=$3}
            else if ($4=="0") {ssd++;solid+=$3}
            else if ($4=="1") {hdd++;spinning+=$3}
            else {unknown++;other+=$3}
          }
          END {print "drives", ssd+0,hdd+0,unknown+0
               printf "drive-bytes %.0f %.0f %.0f %.0f\n",solid,spinning,other,logical
               for(level in levels)print "raid", level}'
        for level in /sys/block/md*/md/level; do
            [ -r "$level" ] && read -r kind < "$level" && printf 'raid %s\n' "$kind"
        done
        ;;
    Darwin)
        printf 'cpu %s\n' "$(sysctl -n machdep.cpu.brand_string)"
        printf 'cpu-cores %s\n' "$(sysctl -n hw.physicalcpu)"
        printf 'ram %s\n' "$(sysctl -n hw.memsize)"
        ioreg -r -c IOAccelerator -d 1 | awk -F ' = ' '
          /"model" = / {gsub(/"/,"",$2);print "gpu "$2}
          /"gpu-core-count" = / {print "gpu-cores "$2}' | head -n 16
        system_profiler SPMemoryDataType -json | awk -F '"' '
          /"dimm_type"/ && $4~/^(LP)?DDR/ {print "ram-type " $4; exit}'
        diskutil list physical | awk '/^\/dev\/disk[0-9]+ / && !seen[$1]++ {print $1}' |
            while IFS= read -r disk; do
                diskutil info "$disk" | awk '
                    /Solid State:/ {state=$NF}
                    /Disk Size:|Total Size:/ && match($0,/\([0-9]+ Bytes\)/) {bytes=substr($0,RSTART+1,RLENGTH-8)}
                    END {print (state=="" ? "Unknown" : state),bytes+0}'
            done | awk '$1=="Yes" {ssd++;solid+=$2;next} $1=="No" {hdd++;spinning+=$2;next} {unknown++;other+=$2}
                         END {print "drives",ssd+0,hdd+0,unknown+0
                              printf "drive-bytes %.0f %.0f %.0f 0\n",solid,spinning,other}'
        diskutil appleRAID list | awk '
            /Type:[[:space:]]*Mirror/ {print "raid 1"}
            /Type:[[:space:]]*Stripe/ {print "raid 0"}'
        ;;
esac
printf 'rift-end\n'
