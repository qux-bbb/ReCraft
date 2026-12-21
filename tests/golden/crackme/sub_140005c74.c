// L1 structure recovery (14 blocks)
void sub_140005c74_l1(void) {
    rax = *(u64*)(rdx);
    rdx = *(u64*)((rax + 0xADDR));
    rax = *(u64*)(rdx);
    r9b = *(u8*)(rax);
    al = *(u8*)(rcx);
    if (al != 0) {
        dl = al;
        do {
            al = dl;
            if (dl == r9b) break;
            rcx += 1;
            al = *(u8*)(rcx);
            dl = al;
        } while (al != 0);
    }
    rcx += 1;
    if (al != 0) {
        while (1) {
            al = *(u8*)(rcx);
            if (al == 0) break;
            al -= 0xADDR;
            if ((al & 0xADDR) == 0) break;
            rcx += 1;
        }
        r8 = rcx;
        do {
            rcx -= 1;
            al = *(u8*)(rcx);
        } while (al == 0xADDR);
        rdx = (rcx - 1);
        rdx = ((al != r9b) ? rcx : rdx);
        r8 -= rdx;
        do {
            al = *(u8*)((r8 + rdx));
            rdx += 1;
            *(u8*)(rdx) = al;
        } while (al != 0);
    }
    return;
}
