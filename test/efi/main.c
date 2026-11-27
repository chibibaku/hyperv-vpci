/* Minimal x64 UEFI check for VirtualPCI. No CRT, EDK II or external libraries.
 * VPCI/EMCL ABI: microsoft/mu_msvm MsvmPkg/{Include/Protocol/Emcl.h,VpcivscDxe}.
 * Run only in the disposable, single-VPCI-device test VM. */
#ifndef _M_X64
#error Build for x64
#endif
typedef unsigned char U8;
typedef unsigned short U16;
typedef unsigned int U32;
typedef unsigned long long U64;
typedef U64 Status;
typedef void *Handle;
typedef struct { U32 a; U16 b, c; U8 d[8]; } Guid;
typedef struct { U64 signature; U32 revision, size, crc, reserved; } Header;
#define ERROR(s) (((Status)(s) >> 63) != 0)
#define DEVICE_ERROR (0x8000000000000007ull)
#define G(a,b,c,d,e,f,g,h,i,j,k) {a,b,c,{d,e,f,g,h,i,j,k}}
static Guid loaded_id = G(0x5b1b31a1,0x9562,0x11d2,0x8e,0x3f,0,0xa0,0xc9,0x69,0x72,0x3b);
static Guid fs_id = G(0x964e5b22,0x6459,0x11d2,0x8e,0x39,0,0xa0,0xc9,0x69,0x72,0x3b);
static Guid path_id = G(0x09576e91,0x6d3f,0x11d2,0x8e,0x39,0,0xa0,0xc9,0x69,0x72,0x3b);
static Guid binding_id = G(0x18a031ab,0xb443,0x4d1a,0xa5,0xc0,0x0c,0x09,0x26,0x1e,0x9f,0x71);
static Guid tag_id = G(0xd84ec320,0x6d36,0x4bdb,0x8d,0x4c,0x8a,0x02,0x05,0x9c,0x33,0xe1);
static Guid emcl_id = G(0x64f8b69a,0x2fe8,0x475d,0x8d,0xba,0x46,0x38,0xc6,0xc8,0xa5,0xae);
static Guid acpi_id = G(0x8868e871,0xe4f1,0x11d3,0xbc,0x22,0,0x80,0xc7,0x3c,0x88,0x81);
typedef struct { Guid id; void *address; } ConfigTable;
typedef struct { Header header; void *fn[44]; } BootServices;
typedef struct { Header header; void *fn[14]; } RuntimeServices;
typedef struct Text Text;
struct Text { void *reset; Status (*output)(Text *, U16 *); };
typedef struct {
    Header header; U16 *vendor; U32 revision;
    Handle input_handle; void *input; Handle output_handle; Text *output;
    Handle error_handle; Text *error; RuntimeServices *runtime; BootServices *boot;
    U64 table_count; ConfigTable *tables;
} SystemTable;
typedef struct { U32 revision; Handle parent; SystemTable *system; Handle device; } LoadedImage;
typedef struct File File;
struct File {
    U64 revision;
    Status (*open)(File *, File **, U16 *, U64, U64);
    Status (*close)(File *); Status (*remove)(File *); void *read;
    Status (*write)(File *, U64 *, void *);
    void *get_position; Status (*set_position)(File *, U64);
    void *get_info, *set_info; Status (*flush)(File *);
};
typedef struct { U64 revision; Status (*open_volume)(void *, File **); } FileSystem;
typedef struct Binding Binding;
struct Binding { void *supported; Status (*start)(Binding *, Handle, void *); void *stop; };
typedef void (*Completion)(void *, void *, U32);
typedef void (*Receive)(void *, void *, void *, U32, U16, U32, void *);
typedef struct Emcl Emcl;
struct Emcl {
    Status (*start)(Emcl *, U32, U32); void (*stop)(Emcl *);
    Status (*send)(Emcl *, void *, U32, void *, U32, Completion, void *);
    Status (*complete)(Emcl *, void *, void *, U32);
    Status (*receive)(Emcl *, Receive, void *, U64);
};
_Static_assert(sizeof(Guid) == 16 && sizeof(Header) == 24, "UEFI ABI");
_Static_assert(sizeof(SystemTable) == 120 && sizeof(File) == 88, "UEFI x64 ABI");
static SystemTable *st;
static Emcl *channel;
static File *result_file;
static volatile U32 done, reply_size, reply[64], found, slot, relation_id;
static char report[4096];
static U64 report_size;

/* UEFI boot-service indices from EFI_BOOT_SERVICES, after its 24-byte header. */
#define BS(index,type) ((type)st->boot->fn[index])
typedef Status (*Protocol)(Handle, Guid *, void **);
typedef Status (*Locate)(U32, Guid *, void *, U64 *, Handle **);
typedef Status (*FreePool)(void *);
typedef Status (*AllocatePages)(U32, U32, U64, U64 *);
typedef Status (*Stall)(U64);
typedef void (*Reset)(U32, Status, U64, void *);
static Status protocol(Handle h, Guid *id, void **out) { return BS(16,Protocol)(h,id,out); }
static void stall(U64 us) { (void)BS(28,Stall)(us); }
static int equal(const void *a, const void *b, U64 n) {
    const U8 *x=a, *y=b; while (n--) if (*x++ != *y++) return 0; return 1;
}
static U32 u32(const void *p) {
    const U8 *s=p; return s[0] | ((U32)s[1]<<8) | ((U32)s[2]<<16) | ((U32)s[3]<<24);
}
static U64 u64(const void *p) { return u32(p) | ((U64)u32((const U8 *)p+4)<<32); }
static void append(const char *s) {
    while (*s && report_size+1 < sizeof(report)) report[report_size++]=*s++;
}
static void value(const char *name, U64 v) {
    int i; append(name); append("=");
    for (i=60;i>=0;i-=4) { char s[2]; s[0]="0123456789abcdef"[(v>>i)&15]; s[1]=0; append(s); }
    append("\r\n");
}
static Status save(void) {
    U64 size=report_size;
    Status s=result_file->set_position(result_file,0);
    if (!ERROR(s)) s=result_file->write(result_file,&size,report);
    if (!ERROR(s) && size != report_size) s=DEVICE_ERROR;
    if (!ERROR(s)) s=result_file->flush(result_file);
    return s;
}
static Status open_result(Handle image) {
    LoadedImage *loaded; FileSystem *fs; File *root, *old; Status s;
    s=protocol(image,&loaded_id,(void **)&loaded); if (ERROR(s)) return s;
    s=protocol(loaded->device,&fs_id,(void **)&fs); if (ERROR(s)) return s;
    s=fs->open_volume(fs,&root); if (ERROR(s)) return s;
    /* Recreate the report so a failed rerun cannot retain an old PASS at EOF. */
    s=root->open(root,&old,(U16 *)L"\\RESULT.TXT",3,0);
    if (!ERROR(s) && old->remove(old)!=0) { root->close(root); return DEVICE_ERROR; }
    s=root->open(root,&result_file,(U16 *)L"\\RESULT.TXT",0x8000000000000003ull,0);
    root->close(root); return s;
}
static void completed(void *ctx, void *buffer, U32 size) {
    U32 i; (void)ctx;
    for (i=0; buffer && i<size/4 && i<64; ++i) reply[i]=u32((U8 *)buffer+4*i);
    reply_size=size; done=1;
}
static void received(void *ctx, void *packet, void *buffer, U32 size, U16 flags, U32 count, void *ranges) {
    const U8 *p=buffer;
    (void)ctx; (void)flags; (void)count; (void)ranges;
    /* The dedicated verification VM has one device on this VPCI channel. */
    if (p && size>=28 && u32(p)==0x42490000 && u32(p+4)==1) {
        relation_id=u32(p+8);
        slot=u32(p+20);
        found=1;
    }
    (void)channel->complete(channel,packet,buffer,size);
}
static int wait_for(volatile U32 *flag) {
    U32 i; for (i=0;i<300;++i) { if (*flag) return 1; stall(10000); } return 0;
}
static int request(U32 *packet, U32 bytes) {
    done=0; reply_size=0; reply[0]=0xffffffff;
    return !ERROR(channel->send(channel,packet,bytes,0,0,completed,0)) && wait_for(&done)
        && reply_size>=4 && reply[0]==0;
}
/* Hyper-V DSDT BIOS OperationRegion points to DSDT_AML_DATA; first 16 bytes
 * describe the low and high MMIO gaps. No AML interpreter is needed here. */
static U64 mmio_base(int low) {
    U64 i, j, k, xsdt_size, dsdt_size; U8 *rsdp=0, *xsdt, *fadt, *dsdt, *bios;
    static const U8 prefix[]={0x5b,0x80,'B','I','O','S',0,0x0c};
    for (i=0;i<st->table_count;++i) if (equal(&st->tables[i].id,&acpi_id,16)) rsdp=st->tables[i].address;
    if (!rsdp || !equal(rsdp,"RSD PTR ",8)) return 0;
    xsdt=(U8 *)u64(rsdp+24); if (!xsdt || !equal(xsdt,"XSDT",4)) return 0;
    xsdt_size=u32(xsdt+4); if (xsdt_size<36 || xsdt_size>1048576) return 0;
    for (j=36;j+8<=xsdt_size;j+=8) {
        fadt=(U8 *)u64(xsdt+j); if (!fadt || !equal(fadt,"FACP",4) || u32(fadt+4)<44) continue;
        dsdt=u32(fadt+4)>=148 ? (U8 *)u64(fadt+140) : 0;
        if (!dsdt) dsdt=(U8 *)(U64)u32(fadt+40);
        if (!dsdt || !equal(dsdt,"DSDT",4)) return 0;
        dsdt_size=u32(dsdt+4); if (dsdt_size<36 || dsdt_size>1048576) return 0;
        for (k=36;k+12<=dsdt_size;++k) if (equal(dsdt+k,prefix,8)) {
            U64 base, length; bios=(U8 *)(U64)u32(dsdt+k+8); if (!bios) return 0;
            if (low) {
                base=u32(bios); length=u32(bios+4);
                if (!base || length<0x2000000ull || base+length>0x100000000ull) return 0;
                return base+0x1000000ull;
            }
            base=(U64)u32(bios+8)<<20; length=(U64)u32(bios+12)<<20;
            /* Dedicated single-device probe: use the last 64 KiB of the gap. */
            if (base<0x100000000ull || length<65536 || base+length<base) return 0;
            return base+length-65536;
        }
    }
    return 0;
}
void _mm_mfence(void);
#pragma intrinsic(_mm_mfence)
static U32 read32(U64 address) { U32 v; _mm_mfence(); v=*(volatile U32 *)address; _mm_mfence(); return v; }
static void write32(U64 address,U32 v) { _mm_mfence(); *(volatile U32 *)address=v; _mm_mfence(); }
static int check_message(U64 bar) {
    /* DWORD MMIO uses little-endian byte order. The final NUL is padding. */
    static const char message[] = "Hello from EFI!";
    const U32 length = sizeof(message)-1;
    U32 i, status;
    int echo_ok = 1;
    for (i=0;i<sizeof(message);i+=4) write32(bar+0x100+i,u32(message+i));
    write32(bar+0x0c,length);
    status=read32(bar+0x10);
    for (i=0;i<sizeof(message);i+=4)
        if (read32(bar+0x800+i)!=u32(message+i)) echo_ok=0;
    value("message_length",length);
    value("message_status",status);
    value("message_echo_ok",(U64)echo_ok);
    return status==length && echo_ok;
}
static int check_pvg_fifo(U64 bar) {
    /* x86 Apple PVG root FIFO, with one GetDeviceInfo request and a reply page. */
    U64 base = 0xffffffffu, ring, response;
    const U32 packet_size = 24;
    U32 i, consumed, reply_key;
    Status s = BS(2,AllocatePages)(1,2,3,&base);
    if (ERROR(s)) { value("pvg_fifo_allocate",s); return 0; }
    ring = base + 4096;
    response = base + 8192;
    write32(base,0); /* Fence stamp page */
    write32(response,0xffffffff);
    write32(ring,0x3a); /* GetDeviceInfo with a key limit */
    write32(ring+4,packet_size);
    write32(ring+8,1); /* Fence stamp */
    write32(ring+12,18); /* Exclusive key limit */
    write32(ring+16,512); /* Eight-byte reply pairs */
    write32(ring+20,(U32)(response>>12));
    write32(bar+0x1030,(U32)(base>>12));
    write32(bar+0x1004,8192);
    write32(bar+0x1010,4096);
    write32(bar+0x1000,1);
    write32(bar+0x1008,packet_size);
    for (i=0;i<300 && read32(bar+0x100c)!=packet_size;++i) stall(10000);
    consumed = read32(bar+0x100c);
    reply_key = read32(response);
    write32(bar+0x1000,0);
    /* Keep the pages allocated until shutdown in case the worker is still draining. */
    value("pvg_fifo_consumed",consumed);
    value("pvg_reply_key",reply_key);
    return consumed==packet_size && reply_key==1; /* Max sample count */
}
static int apple_pvg;
static int check_device(void) {
    static U32 p[52];
    U32 config_id, config_magic, config_echo, bar_magic, bar_version, bar_echo;
    U64 config=mmio_base(0), bar=config+8192; int ok, cleanup;
    if (!config) { append("FAIL=no_mmio_gap\r\n"); return 0; }
    value("config_window",config);
    p[0]=0x42490007; p[2]=(U32)config; p[3]=(U32)(config>>32);
    if (!request(p,16)) { append("FAIL=fdo_d0\r\n"); return 0; }
    p[0]=0x42490005; p[1]=slot;
    if (!request(p,8) || reply_size<28) {
        append("FAIL=bar_requirements\r\n"); return 0;
    }
    apple_pvg = reply[1]==0xffffc000 && reply[2]==0;
    if (apple_pvg) {
        bar=mmio_base(1);
        if (!bar) { append("FAIL=no_low_mmio_gap\r\n"); return 0; }
    } else if (reply[1]!=0xfffff004 || reply[2]!=0xffffffff) {
        append("FAIL=bar_requirements\r\n"); return 0;
    }
    value("bar0",bar);
    /* AssignedResources2: 6 packed(4), 20-byte CM descriptors; no MSI. */
    p[0]=0x42490016; p[1]=slot; p[2]=3; p[3]=(U32)bar; p[4]=(U32)(bar>>32);
    p[5]=apple_pvg ? 0x4000 : 4096;
    if (!request(p,sizeof(p))) { append("FAIL=assigned_resources\r\n"); return 0; }
    p[0]=0x42490004; p[1]=slot; p[2]=1;
    if (!request(p,12)) { append("FAIL=pdo_d0\r\n"); return 0; }
    append("stage=config_read_write\r\n"); if (ERROR(save())) return 0;
    write32(config,slot);
    config_id=read32(config+0x1000);
    value("vendor_id",config_id&0xffff); value("device_id",config_id>>16);
    if (apple_pvg) {
        U32 version;
        write32(config+0x1010,(U32)bar); write32(config+0x1004,6);
        write32(bar+0x1034,0x3e); version=read32(bar+0x1034);
        value("pvg_version",version);
        ok=config_id==0xeeee106b && version==0x3e && check_pvg_fifo(bar);
        goto cleanup;
    }
    config_magic=read32(config+0x1040);
    write32(config+0x1044,0x1234abcd); config_echo=read32(config+0x1044);
    value("config_magic",config_magic); value("config_scratch",config_echo);
    append("stage=bar0_read_write\r\n"); if (ERROR(save())) return 0;
    write32(config+0x1014,(U32)(bar>>32)); write32(config+0x1010,(U32)bar); write32(config+0x1004,2);
    bar_magic=read32(bar); write32(bar+8,0x89abcdef); bar_echo=read32(bar+8);
    bar_version=read32(bar+4);
    value("bar0_magic",bar_magic); value("bar0_scratch",bar_echo);
    value("bar0_version",bar_version);
    ok=config_id==relation_id && config_magic==0x56435049 && config_echo==0x1234abcd
        && bar_magic==0x56435049 && bar_echo==0x89abcdef;
    append("stage=bar0_message\r\n"); if (ERROR(save())) return 0;
    ok &= bar_version==2 && check_message(bar);
cleanup:
    p[0]=0x42490004; p[1]=slot; p[2]=4; cleanup=request(p,12);
    p[0]=0x42490011; p[1]=slot; cleanup &= !ERROR(channel->send(channel,p,8,0,0,0,0));
    p[0]=0x42490008; cleanup &= request(p,4);
    value("cleanup_ok",(U64)cleanup);
    return ok && cleanup;
}
static int is_vpci(U8 *path) {
    static const U8 id[]={0x1d,0xf6,0xc4,0x44,0x44,0x44,0,0x44,0x9d,0x52,0x80,0x2e,0x27,0xed,0xe1,0x9f};
    U32 total=0, n, i;
    while (total+4<=4096 && path[0]!=0x7f) {
        n=path[2] | ((U32)path[3]<<8); if (n<4 || n>4096-total) return 0;
        for (i=4;i+16<=n;++i) if (equal(path+i,id,16)) return 1;
        path+=n; total+=n;
    }
    return 0;
}
static int probe(void) {
    Handle *paths=0, *tags=0; U64 path_count=0, tag_count=0, i, j; int ok=0;
    Status s=BS(36,Locate)(2,&path_id,0,&path_count,&paths);
    if (ERROR(s)) return 0;
    s=BS(36,Locate)(2,&tag_id,0,&tag_count,&tags);
    if (!ERROR(s)) for (i=0;i<path_count;++i) {
        U8 *path; U32 p[2];
        if (ERROR(protocol(paths[i],&path_id,(void **)&path)) || !is_vpci(path)) continue;
        for (j=0;j<tag_count;++j) {
            Binding *binding;
            if (!ERROR(protocol(tags[j],&binding_id,(void **)&binding))) (void)binding->start(binding,paths[i],0);
        }
        if (ERROR(protocol(paths[i],&emcl_id,(void **)&channel))) continue;
        if (ERROR(channel->receive(channel,received,0,8))) break;
        if (ERROR(channel->start(channel,16,16))) break;
        p[0]=0x42490013; p[1]=0x10002;
        if (request(p,8)) {
            found=0; p[0]=0x42490001;
            if (!ERROR(channel->send(channel,p,4,0,0,0,0)) && wait_for(&found)) {
                value("slot",slot); ok=check_device();
            } else append("FAIL=device_not_found\r\n");
        } else append("FAIL=vpci_version\r\n");
        channel->stop(channel); break;
    }
    if (tags) (void)BS(6,FreePool)(tags);
    (void)BS(6,FreePool)(paths); return ok;
}
Status efi_main(Handle image,SystemTable *system) {
    Status s; int ok; st=system;
    /* Disable the firmware's boot watchdog; protocol waits have 3s bounds. */
    typedef Status (*Watchdog)(U64,U64,U64,U16 *);
    (void)BS(29,Watchdog)(0,0,0,0);
    s=open_result(image); if (ERROR(s)) return s;
    append("EFI_C_PROBE\r\nstage=waiting_for_attach\r\n"); s=save(); if (ERROR(s)) return s;
    st->output->output(st->output,(U16 *)L"VirtualPCI: waiting 15 seconds for host attach...\r\n");
    stall(15000000);
    ok=probe();
    append(!ok ? "result=FAIL\r\n" : apple_pvg ? "result=PASS_APPLE_PVG_FIFO\r\n"
        : "result=PASS_CONFIG_MMIO_MESSAGE\r\n");
    s=save(); result_file->close(result_file);
    st->output->output(st->output,(U16 *)(ok ? L"VirtualPCI PASS\r\n" : L"VirtualPCI FAIL (see RESULT.TXT)\r\n"));
    ((Reset)st->runtime->fn[10])(2,ERROR(s) ? s : (ok ? 0 : DEVICE_ERROR),0,0);
    return DEVICE_ERROR;
}
