// L1 structure recovery (23 blocks)
void sub_140012f3c_l1(void) {
    r13 = rcx;
    r14d = 0xADDR;
    LocalAlloc(0xADDR, 0xADDR);
    rbx = rax;
    if (rax == 0) {
        eax = 0;
    } else {
        rdi = off_1400295b0;
        do {
            ebp = 0;
            r12d = (r14 - 1);
            r15 = rdi;
            esi = 0;
            rdi = off_140029790;
            do {
                rdx = *(u64*)(r15);
                edx = *(u32*)(rdx);
                LoadStringW(r13, *(u32*)(rdx), rbx, r14d);
                if (eax >= r12d /* signed */) break;
                esi += 1;
                ebp += 1;
                esi += eax;
                r15 += 8;
            } while (r15 < rdi /* signed */);
            LocalFree(rbx);
            rdi = off_1400295b0;
            r14d += r14d;
            rdx = (int64)(r14d);
            rdx += rdx;
            LocalAlloc(0xADDR, (rdx + rdx));
            rbx = rax;
        } while (rax != 0);
    }
    return;
}
