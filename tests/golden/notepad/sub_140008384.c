// L1 structure recovery (9 blocks)
void sub_140008384_l1(void) {
    rax = (rdx - 1);
    r10 = r8;
    if (rax > 0xADDR) {
        eax = 0xADDR;
        if (rdx != 0) {
            *(u16*)(rcx) = 0xADDR;
        }
        return;
    }
    r9 -= rdx;
    r10 -= rcx;
    do {
        rax = (r9 + rdx);
        if (rax == 0) break;
        eax = (uint32)(*(u16*)((r10 + rcx)));
        if (ax == 0) break;
        *(u16*)(rcx) = ax;
        rcx += 2;
        rdx -= 1;
    } while (rdx != 0);
    rax = (rcx - 2);
    rax = ((rdx != 0) ? rcx : rax);
    rdx = -(rdx);
    *(u16*)(rax) = 0xADDR;
    eax = ((rdx != 0) ? -1 : 0);
    eax = (~(eax) & 0xADDR);
    return;
}
