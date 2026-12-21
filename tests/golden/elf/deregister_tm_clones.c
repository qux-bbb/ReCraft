// L1 structure recovery (4 blocks)
void deregister_tm_clones_l1(void) {
    rax = 0xADDR;
    if (rax == 0xADDR) {
        return;
    }
    rax = *(u64*)(0xADDR);
    if (rax == 0) {
        return;
    }
    __asm("jmp rax");
}
