# megaraid_sas publishes its in-memory logical drive layout in debugfs.
# Read only the kernel's normalized map, never raw disks or firmware registers.
# The host/target keys and the dump stay inside the disk inventory pipeline.
# Linux drivers/scsi/megaraid/megaraid_sas_{debugfs.c,fusion.h,fp.c}.
rift_megaraid_map() {
    # MR_DRV_RAID_MAP_ALL is 40 bytes of header, 512 device handles,
    # 512 target indexes, 512 array descriptors and 512 span maps.
    # Request one extra byte so a different ABI cannot match by prefix.
    timeout -k 1 2 od -A n -v -t u1 -N 1332265 "$1" | awk -v host="$2" '
        function u16(at) { return b[at] + b[at+1]*256 }
        function u32(at) { return u16(at) + u16(at+2)*65536 }
        BEGIN { target=40+512*8; base=target+512*2+512*64
                stride=128+32+8*296; size=base+512*stride }
        {
            # The 256 targets on SCSI channels 2/3 share one controller.
            # Retain only the header, index, LD headers and span widths.
            if(n<40 || (n+NF>target && n<target+512)) {
                for(i=1;i<=NF;i++) b[n+i-1]=$i+0
                if(n<34 && n+NF>=34) count=u16(32)
                if(count>256) exit
            } else if(n+NF>base && n<base+stride*count) {
                for(i=1;i<=NF;i++) {
                    off=(n+i-1-base)%stride
                    if((off>=8 && off<26) || (off>=186 && (off-186)%296==0))
                        b[n+i-1]=$i+0
                }
            }
            n+=NF
        }
        END {
            # The logical layout is normalized by the driver. totalSize
            # reflects its dynamic, 256-VD or legacy firmware format.
            total=u32(0)
            if(n!=size || count<1 || count>256) exit
            if(total!=size && total!=665896 && !(count<=64 && total==10408+stride*count)) exit
            for(i=0;i<count;i++) {
                ld=base+i*stride
                id=u16(ld+24)
                if(id>=256 || u16(target+2*id)!=i || seen[id]++) exit
                if(!u32(ld+8) && !u32(ld+12)) exit
                depth=b[ld+16]; level=b[ld+17]; width=b[ld+19]
                if(depth<1 || depth>8 || width>32) exit
                if(level!~/^(0|1|5|6|10|50|60)$/) continue
                members=0
                for(j=0;j<depth;j++){
                    # MR_SPAN_BLOCK_INFO.span.spanRowSize for uneven spans.
                    row=b[ld+160+j*296+26]
                    if(!row) row=width
                    if(row<1 || row>32) exit
                    members+=row
                }
                # Span depth, or an explicit matching primary/secondary
                # pair, distinguishes e.g. RAID 10 from a two-way mirror.
                primary=b[ld+22]; secondary=b[ld+23]
                if((depth>1 || (primary==level && secondary==1)) &&
                   (level==1 || level==5 || level==6)) level*=10
                if((level==1 && members<2) || (level==5 && members<3) ||
                   (level==6 && members<4) || (level==10 && members<4) ||
                   (level==50 && members<6) || (level==60 && members<8)) exit
                layout[id]="raid" level " " members
            }
            for(id in layout) print "map",host,id,layout[id]
        }'
}

rift_scsi_layouts() {
    for controller in /sys/class/scsi_host/host*; do
        [ -r "$controller/proc_name" ] || continue
        read -r driver < "$controller/proc_name" || continue
        [ "$driver" = megaraid_sas ] || continue
        host=${controller##*host}
        case "$host" in ''|*[!0-9]*) continue ;; esac
        # Channels 0 and 1 expose physical devices, 2 and 3 logical drives.
        for scsi in /sys/class/scsi_disk/"$host":[23]:*:0; do
            [ -d "$scsi/device/block" ] || continue
            addr=${scsi##*/}; addr=${addr#*:}
            channel=${addr%%:*}; addr=${addr#*:}; id=${addr%%:*}
            case "$id" in ''|*[!0-9]*) continue ;; esac
            [ "$id" -lt 128 ] || continue
            for disk in "$scsi"/device/block/*; do
                [ -d "$disk" ] && printf 'ld %s %s %d\n' "${disk##*/}" "$host" "$(((channel-2)*128+id))"
            done
        done
        dump=/sys/kernel/debug/megaraid_sas/scsi_host$host/raidmap_dump
        if { [ -e "$dump" ] && [ ! -r "$dump" ]; } ||
           { [ -d /sys/kernel/debug ] && [ ! -x /sys/kernel/debug ]; }; then
            printf 'map-denied\n'
            continue
        fi
        [ -r "$dump" ] && command -v od >/dev/null && command -v timeout >/dev/null || continue
        revision=$(cat "$controller/raid_map_id")
        layouts=$(rift_megaraid_map "$dump" "$host")
        # A concurrent rebuild/reconfiguration can switch active maps.
        [ -n "$layouts" ] && [ "$revision" = "$(cat "$controller/raid_map_id")" ] &&
            printf '%s\n' "$layouts"
    done
}
