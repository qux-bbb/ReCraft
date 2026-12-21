// L1 structure recovery (3 blocks)
void sub_140001ffc_l1(void) {
    rax = (int64)(*(u32*)(rdx));
    rax += rcx;
    if (*(u32*)((rdx + 4)) >= 0 /* signed */) {
        r9 = (int64)(*(u32*)((rdx + 4)));
        rdx = (int64)(*(u32*)((rdx + 8)));
        rcx = *(u64*)((r9 + rcx));
        r8 = (int64)(*(u32*)((rdx + rcx)));
        r8 += r9;
        rax += r8;
    }
    return;
}
