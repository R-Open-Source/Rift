# rift-host-stats-v1
# Read-only, no installation. Send only numeric utilization, never command or file names.
export LC_ALL=C
export PATH=/usr/bin:/bin:/usr/sbin:/sbin:/usr/local/bin
exec 2>/dev/null
os=$(uname -s)

linux_sample() {
    if [ -r /proc/stat ]; then
        {
            head -n 1 /proc/stat
            sleep 0.25 || sleep 1
            head -n 1 /proc/stat
        } | awk '$1=="cpu" && NF>=5 {
            total=0
            for (i=2;i<=9;i++) total+=$i
            idle=$5+$6
            if (NR==2 && total>last) printf "cpu %.0f\n", 100*(1-(idle-prev)/(total-last))
            last=total
            prev=idle
        }'
    fi
    awk '/^MemTotal:/ {t=$2} /^MemAvailable:/ {a=$2; ok=1}
        END {if (ok && t>0) printf "mem %.0f\n", 100*(t-a)/t}' /proc/meminfo
    for card in /sys/class/drm/card[0-9]*/device/gpu_busy_percent; do
        if [ -r "$card" ] && read -r usage < "$card"; then
            printf 'gpu %s\n' "$usage"
        fi
    done
    if command -v nvidia-smi >/dev/null; then
        timeout 2 nvidia-smi --query-gpu=utilization.gpu --format=csv,noheader,nounits |
            awk '$1 ~ /^[0-9]+$/ {print "gpu", $1}'
    fi
}

mac_sample() {
    top -l 2 -s 1 -n 0 | awk '/^CPU usage:/ {idle=$7; sub(/%/,"",idle); n++}
        END {if (n==2) printf "cpu %.0f\n", 100-idle}'
    vm_stat | awk -v total="$(sysctl -n hw.memsize)" '
        /page size of/ {size=$(NF-1)}
        /^(Pages wired down|Anonymous pages|Pages occupied by compressor):/ {used+=$NF}
        END {if (total>0 && size>0 && used>0) printf "mem %.0f\n", 100*used*size/total}'
    ioreg -r -c IOAccelerator -d 1 |
        sed -n 's/.*"Device Utilization %"=\([0-9][0-9]*\).*/gpu \1/p'
}

volume=/
if [ "$os" = Darwin ] && [ -d /System/Volumes/Data ]; then volume=/System/Volumes/Data; fi
printf 'rift-ready\n'
while IFS= read -r request; do
    case "$request" in
        ping) printf 'rift-pong\n' ;;
        sample)
            case "$os" in
                Linux) linux_sample ;;
                Darwin) mac_sample ;;
            esac
            df -Pk "$volume" | awk 'NR==2 && $2>0 {printf "disk %.0f\n", 100*($2-$4)/$2}'
            printf 'rift-end\n'
            ;;
        *) break ;;
    esac
done
