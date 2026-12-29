# Read just the array level and member count. Keep all controller output
# (including serials, volume labels and WWNs) on the server.
rift_raid_table() {
    awk '
        function emit(level, n) {
            gsub(/[-_ ]/,"",level)
            if(level ~ /^raid([01456]|10|50|60|0[+]1|1[+]0)$/) {
                print "array",level,n+0
                found=1
            }
        }
        function flush(    key) {
            for(key in layout) {emit(layout[key],count[key]);delete layout[key]}
            for(key in count) delete count[key]
            for(key in slot) delete slot[key]
        }
        function mega(    level) {
            if(primary=="") return
            level=primary
            if(depth>1 && primary~/^[156]$/) level=primary "0"
            if(per_span && depth) members=per_span*depth
            emit("raid" level, members)
            members=depth=per_span=0;primary=""
        }
        {
            line=tolower($0)
            if (line ~ /permission denied|access denied|insufficient privilege|not permitted|must be root|requires root|root privilege|administrator privilege|as root|not have permission/) denied=1
        }
        # StorCLI / PERCCLI. Join virtual drives with physical rows by
        # controller and drive group. Do not count hot spares or the VD row.
        line ~ /^[ \t]*controller[ \t]*=/ {flush();next}
        $1~/^[0-9]+\/[0-9]+$/ && tolower($2)~/^raid/ {
            split($1,id,"/");layout[id[1]]=tolower($2);next
        }
        $1~/^[0-9]*:[0-9]+$/ && $2~/^[0-9]+$/ && $4~/^[0-9]+$/ &&
            tolower($3)!~/^(ghs|dhs|ugood|jbod)$/ && !slot[$1]++ {count[$4]++;next}
        # HPE Smart Array: each array has logical drives and physical members.
        line ~ /^[ \t]*(array [a-z0-9]+|unassigned|smart array|hpe smart)/ {flush();next}
        line ~ /logicaldrive [0-9]+/ && match(line,/raid[ _-]*[0-9]+([+][01])?/) {
            layout[1]=substr(line,RSTART,RLENGTH);next
        }
        line ~ /^[ \t]*physicaldrive / && line !~ /spare/ {count[1]++;next}
        # MegaCLI LDInfo reports one logical drive at a time.
        sub(/^[ \t]+/,"",line)
        line ~ /^virtual drive:/ {mega(); next}
        line ~ /^raid level/ && match(line,/primary-[0-9]+/) {primary=substr(line,RSTART+8,RLENGTH-8);next}
        line ~ /^number of drives[ \t]*:/ {members=$NF+0;next}
        line ~ /^number of drives per span[ \t]*:/ {per_span=$NF+0;next}
        line ~ /^span depth[ \t]*:/ {depth=$NF+0;next}
        END {flush();mega()
             if (!found && denied) print "raid-query denied"
             else if (!found) print "raid-query incomplete"}
    '
}

rift_raid_info() {
    # Only existing system installations. Permit a second CLI for hosts with
    # different controller families, never run the same symlink target twice.
    command -v timeout >/dev/null || { printf 'raid-query incomplete\n';return 0; }
    result=missing
    first=
    for cli in /opt/MegaRAID/storcli/storcli64 /opt/MegaRAID/storcli/storcli \
        /opt/MegaRAID/storcli2/storcli2 /opt/MegaRAID/storcli2/storcli2_64 \
        /opt/MegaRAID/perccli/perccli64 /opt/MegaRAID/perccli/perccli \
        /opt/MegaRAID/perccli2/perccli2 /opt/dell/perccli/perccli64 /opt/raid/storcli64 \
        /opt/smartstorageadmin/ssacli/bin/ssacli /opt/hp/hpssacli/bin/hpssacli \
        /opt/MegaRAID/MegaCli/MegaCli64 /opt/MegaRAID/MegaCli/MegaCli \
        /usr/sbin/storcli64 /usr/sbin/storcli /usr/bin/storcli /usr/bin/storcli64 \
        /usr/sbin/storcli2 /usr/bin/storcli2 /usr/bin/perccli2 /usr/sbin/perccli2 \
        /usr/sbin/perccli64 /usr/bin/perccli64 /usr/sbin/perccli /usr/bin/perccli \
        /usr/local/sbin/storcli64 /usr/local/sbin/storcli /usr/local/bin/storcli64 \
        /usr/local/bin/storcli /usr/local/bin/storcli2 /usr/local/sbin/storcli2 \
        /usr/local/bin/perccli64 /usr/local/sbin/perccli64 /usr/local/bin/perccli \
        /usr/sbin/ssacli /usr/sbin/hpssacli /usr/bin/ssacli /usr/sbin/hpacucli \
        /usr/sbin/MegaCli64 /usr/sbin/megacli /usr/bin/megacli; do
        [ -f "$cli" ] && [ -x "$cli" ] || continue
        [ -n "$first" ] && [ "$first" -ef "$cli" ] && continue
        case "$cli" in
            *ssacli|*hpacucli) set -- ctrl all show config ;;
            *MegaCli64|*MegaCli|*megacli) set -- -LDInfo -Lall -aALL -NoLog ;;
            *) set -- /call show nolog ;;
        esac
        reply=$(timeout -k 1 2 "$cli" "$@" </dev/null 2>&1 | rift_raid_table)
        case "$reply" in
            array\ *) printf '%s\n' "$reply";return ;;
            'raid-query denied') result=denied ;;
            *) [ "$result" = missing ] && result=incomplete ;;
        esac
        [ -z "$first" ] || break
        first=$cli
    done
    printf 'raid-query %s\n' "$result"
}
