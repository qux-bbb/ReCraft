// L1 structure recovery (5 blocks)
void type:.eq.internal/abi.ITab_l1(void) {
    rcx = *(u64*)(rax);
    if (*(u64*)(rbx) != rcx) {
        eax = 0;
        return;
    }
    rcx = *(u64*)((rax + 8));
    if (*(u64*)((rbx + 8)) != rcx) {
        eax = 0;
        return;
    }
    if (*(u32*)((rbx + 0xADDR)) != *(u32*)((rax + 0xADDR))) {
        eax = 0;
        return;
    }
    rcx = *(u64*)((rbx + 0xADDR));
    al = (uint8)((*(u64*)((rax + 0xADDR)) == rcx));
    return;
}
