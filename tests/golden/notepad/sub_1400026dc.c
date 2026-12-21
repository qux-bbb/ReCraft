// L1 structure recovery (1 blocks)
void sub_1400026dc_l1(void) {
    *(u64*)((rcx + 0xADDR)) = 0;
    *(u64*)((rcx + 8)) = "bad array new length";
    *(u64*)(rcx) = "`'";
    rax = rcx;
    return;
}
