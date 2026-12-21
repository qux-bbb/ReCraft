// L1 structure recovery (4 blocks)
void deregister_tm_clones_l1(void) {
    __x86.get_pc_thunk.dx();
    edx += 0xADDR;
    ecx = (edx + 0xADDR);
    eax = (edx + 0xADDR);
    if (eax == ecx) {
        return;
    }
    eax = *(u32*)((edx - 0xADDR));
    if (eax == 0) {
        return;
    }
    var_18 = ebp;
    var_0 = ecx;
    (*eax)();
    return;
}
