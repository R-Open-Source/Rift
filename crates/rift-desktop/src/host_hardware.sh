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
        # Each online logical CPU contributes one thread. Physical core IDs
        # may repeat on another package. Do not infer SMT or sockets from a SKU.
        topology=$(lscpu -p=socket,core | awk -F, '
            !/^#/ && NF == 2 {
                threads++
                if ($1 !~ /^[0-9]+$/) {missing=1;next}
                if (!packages[$1]++) sockets++
                if ($2 !~ /^[0-9]+$/) {partial=1;next}
                if (!seen[$1,$2]++) cores++
            }
            END {if (threads) print "cpu-threads",threads
                 if (!missing && sockets) print "cpu-sockets",sockets
                 if (!missing && !partial && cores) print "cpu-cores",cores}')
        if [ -n "$topology" ]; then
            printf '%s\n' "$topology"
        else
            awk -F ': *' '
                /^processor[ \t]*:/ {threads++}
                /^physical id/ {socket=$2; if(!packages[socket]++) sockets++}
                /^core id/ && socket!="" && !seen[socket,$2]++ {cores++}
                /^$/ {socket=""}
                END {if(threads) print "cpu-threads",threads
                     if(sockets) print "cpu-sockets",sockets
                     if(cores) print "cpu-cores",cores}' /proc/cpuinfo
        fi
        # Report the kernel-visible total. Firmware slot lists may be partial,
        # duplicated or include memory reserved by the platform.
        total_kib=$(awk '$1=="MemTotal:" && $2~/^[0-9]+$/ && $2+0>0 && $3=="kB" {print $2;exit}' /proc/meminfo)
        if [ -z "$total_kib" ] && command -v getconf >/dev/null; then
            total_kib=$({ getconf _PHYS_PAGES && getconf PAGE_SIZE; } | awk '
                NR==1 && /^[0-9]+$/ {pages=$1}
                NR==2 && /^[0-9]+$/ && pages>0 && $1>0 {printf "%.0f",pages*($1/1024)}')
        fi
        if [ -n "$total_kib" ]; then printf 'ram-total-kib %s\n' "$total_kib"; fi
        # Use DMI only for the generation, never for capacity.
        if command -v udevadm >/dev/null; then
            udevadm info -q property -p /sys/devices/virtual/dmi/id | awk -F= '
                /^MEMORY_DEVICE_[0-9]+_TYPE=/ && $2~/^(LP)?DDR[1-9]/ {print "ram-type " $2;exit}'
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
        # Trace / back through partitions, device mapper, LVM and md. Names
        # are only join keys inside this pipeline. The client gets no paths.
        root_source=$(findmnt -nro SOURCE --target / | head -n 1 | cut -d '[' -f 1)
        # /dev/root and a UUID alias may have disappeared after boot. The
        # kernel device number still identifies the mounted filesystem.
        if [ -z "$root_source" ] || [ "$root_source" = /dev/root ] || [ "${root_source#/dev/}" = "$root_source" ]; then
            devno=$(awk '$5=="/" {print $3;exit}' /proc/self/mountinfo)
            root_source=/dev/block/$devno
        fi
        inventory=$({
            rift_scsi_layouts
            # Drivers such as hpsa may provide a per-volume level directly.
            # Linux's generic RAID transport exposes a nested level attribute.
            for dev in /sys/class/scsi_disk/*/device; do
                for attr in "$dev/raid_level" "$dev"/raid_devices/*/level; do
                    [ -r "$attr" ] || continue
                    read -r level < "$attr" || continue
                    for node in "$dev"/block/*; do
                        [ -d "$node" ] && printf 'disk-level %s %s\n' "${node##*/}" "$level"
                    done
                done
            done
            if command -v lsblk >/dev/null; then
                lsblk -sbnro KNAME,TYPE,SIZE,ROTA,MODEL "$root_source" |
                    awk '$2=="disk" {print "root",$1;print}'
                lsblk -bnro KNAME,TYPE,SIZE,ROTA,MODEL
            else
                rootdev=$(readlink -f "$root_source")
                for disk in /sys/block/*; do
                    [ -e "$disk/device" ] && [ -r "$disk/size" ] || continue
                    read -r size < "$disk/size" || continue
                    rota=$(cat "$disk/queue/rotational") || rota=unknown
                    name=$(basename "$disk")
                    [ "$rootdev" = "/dev/$name" ] || [ -f "$disk/$(basename "$rootdev")/partition" ] && printf 'root %s\n' "$name"
                    printf '%s disk %s %s %s\n' "$name" "$((size * 512))" "$rota" "$(cat "$disk/device/model")"
                done
            fi
        } | awk '
            $1=="map-denied" {print "raid-query denied";next}
            $1=="map" {geometry[$2,$3]=$4 ":" $5;next}
            $1=="ld" {logical_id[$2]=$3 SUBSEP $4;next}
            $1=="disk-level" {
                level=tolower($3 $4);gsub(/[ _-]/,"",level);sub(/^raid/,"",level)
                if(level~/^([01456]|10|50|60|0[+]1|1[+]0)$/) direct[$2]="raid" level ":0"
                next
            }
            $1=="root" {os[$2]=1;next}
            $2 ~ /^raid[0-9]+$/ {levels[$2]=1;next}
            $2=="disk" && $3>0 && !seen[$1]++ {
                if ($1~/^(zram|ram|loop|fd|sr|nbd|rbd|zd|drbd|dm-|md)[0-9]/ || $1~/^mmcblk[0-9]+(boot[0-9]+|rpmb)$/) next
                model=$5
                for(i=6;i<=NF;i++) model=model " " $i
                gsub(/\\x20/," ",model)
                line=tolower(model)
                layout=""
                if ($1 in logical_id || $1 in direct) {
                    kind="logical"
                    layout=direct[$1]
                    if ($1 in logical_id && logical_id[$1] in geometry)
                        layout=geometry[logical_id[$1]]
                } else if(match(line,/raid[ _-]*[0-9]+([+][01])?/)) {
                    level=substr(line,RSTART,RLENGTH);gsub(/[ _-]/,"",level)
                    if(level~/^raid([01456]|10|50|60|0[+]1|1[+]0)$/) {
                        levels[level]=1;layout=level ":0"
                    }
                    kind="logical"
                } else if(line~/megaraid|logical volume|perc [hse][0-9]|raid volume|^mr[89][0-9][0-9][0-9]-[0-9]+[ie]/) {
                    kind="logical"
                } else if ($1~/^(vd|xvd)[a-z]/ || line~/qemu|vmware|virtual disk|virtual hd|vbox|virtio|elastic block store|persistentdisk/) kind="virtual"
                else if ($4=="0") kind="ssd"
                else if ($4=="1") kind="hdd"
                else kind="unknown"
                if (kind=="logical") {logical+=$3; levels["controller"]=1}
                else if (kind=="ssd") {ssd++;solid+=$3}
                else if (kind=="hdd") {hdd++;spinning+=$3}
                else {unknown++;other+=$3}
                if (layout!="") kind=kind ":" layout
                if (records++<128) printf "drive %s %d %.0f %s\n",kind,os[$1]+0,$3,substr(model,1,80)
            }
            END {print "drives",ssd+0,hdd+0,unknown+0
                 printf "drive-bytes %.0f %.0f %.0f %.0f\n",solid,spinning,other,logical
                 for(level in levels)print "raid",level}')
        printf '%s\n' "$inventory"
        # If sysfs isn't mounted (e.g. a restricted environment), mdstat
        # still records the active software layout and member slots.
        if [ -r /proc/mdstat ]; then
            awk '/^md[^ ]* *: *active / {
                 level="";n=0
                 for(i=4;i<=NF;i++) {
                    if($i~/^raid[0-9]+$/) level=$i
                    if($i~/\[[0-9]+\]/ && $i!~/\(S\)/) n++
                 }
                 if(level) print $1,level,n
            }' /proc/mdstat | while read -r md level members; do
                [ -r "/sys/block/$md/md/level" ] || printf 'array %s %s\n' "$level" "$members"
            done
        fi
        for path in /sys/block/md*/md; do
            [ -r "$path/level" ] || continue
            read -r level < "$path/level" || continue
            printf 'array %s %s\n' "$level" "$(cat "$path/raid_disks")"
        done
        if printf '%s\n' "$inventory" | grep -q '^raid controller$' ||
           grep -qsE '^(megaraid_sas|aacraid|hpsa|smartpqi|3w-9xxx|mpi3mr)$' /sys/class/scsi_host/host*/proc_name ||
           grep -qs '^0x0104' /sys/bus/pci/devices/*/class; then
            printf 'raid-controller yes\n'
            # A complete per-volume map is stronger than a global CLI summary.
            if ! printf '%s\n' "$inventory" | grep -q '^drive logical:' ||
               printf '%s\n' "$inventory" | grep -q '^drive logical '; then
                answer=$(rift_raid_info)
                if [ "$answer" != 'raid-query missing' ] ||
                   ! printf '%s\n' "$inventory" | grep -q '^raid-query denied$'; then
                    printf '%s\n' "$answer"
                fi
            fi
        fi
        ;;
    Darwin)
        printf 'cpu %s\n' "$(sysctl -n machdep.cpu.brand_string)"
        printf 'cpu-cores %s\n' "$(sysctl -n hw.physicalcpu)"
        printf 'cpu-threads %s\n' "$(sysctl -n hw.logicalcpu)"
        printf 'cpu-sockets %s\n' "$(sysctl -n hw.packages)"
        printf 'ram %s\n' "$(sysctl -n hw.memsize)"
        ioreg -r -c IOAccelerator -d 1 | awk -F ' = ' '
          /"model" = / {gsub(/"/,"",$2);print "gpu "$2}
          /"gpu-core-count" = / {print "gpu-cores "$2}' | head -n 16
        system_profiler SPMemoryDataType -json | awk -F '"' '
          /"dimm_type"/ && $4~/^(LP)?DDR/ {print "ram-type " $4; exit}'
        # A booted APFS snapshot belongs to a synthesized container. Resolve
        # the physical stores of that container before matching whole disks.
        system_disks=$(diskutil info / | awk '
            /APFS Physical Store:/ {name=$NF; sub(/s[0-9]+$/,"",name); print name; seen=1}
            /Part of Whole:/ {whole=$NF}
            END {if(!seen && whole) print whole}')
        diskutil list physical | awk '/^\/dev\/disk[0-9]+ / && !seen[$1]++ {print $1}' |
            while IFS= read -r disk; do
                boot=0
                if printf '%s\n' "$system_disks" | grep -Fxq "$(basename "$disk")"; then boot=1; fi
                diskutil info "$disk" | awk -v boot="$boot" '
                    /Solid State:/ {state=$NF}
                    /Device \/ Media Name:/ {sub(/^.*Name:[ \t]+/,"");model=$0}
                    /Disk Size:|Total Size:/ && match($0,/\([0-9]+ Bytes\)/) {bytes=substr($0,RSTART+1,RLENGTH-8)}
                    END {printf "%s %d %.0f %s\n",(state=="Yes" ? "ssd" : (state=="No" ? "hdd" : "unknown")),boot,bytes+0,substr(model,1,80)}'
            done | awk '
                {print "drive",$0}
                $1=="ssd" {ssd++;solid+=$3;next}
                $1=="hdd" {hdd++;spinning+=$3;next}
                {unknown++;other+=$3}
                END {print "drives",ssd+0,hdd+0,unknown+0
                     printf "drive-bytes %.0f %.0f %.0f 0\n",solid,spinning,other}'
        diskutil appleRAID list | awk '
            /Type:[[:space:]]*Mirror/ {print "raid 1"}
            /Type:[[:space:]]*Stripe/ {print "raid 0"}'
        ;;
esac
printf 'rift-end\n'
