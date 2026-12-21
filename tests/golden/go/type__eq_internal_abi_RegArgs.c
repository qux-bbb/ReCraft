// L1 structure recovery (3 blocks)
void type:.eq.internal/abi.RegArgs_l1(void) {
    while (rsp <= *(u64*)((r14 + 0xADDR))) {
        runtime.morestack_noctxt();
        continue;
    }
    runtime.memequal(0xADDR);
    return;
}
