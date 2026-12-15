// L1 structure recovery (3 blocks)
void _init_l1(void) {
    __x86.get_pc_thunk.bx();
    ebx += 0xADDR;
    eax = *(u32*)((ebx - 8));
    if (eax != 0) {
        (*eax)();
    }
    return;
}
