// L1 structure recovery (1 blocks)
void sub_140002674_l1(void) {
    *(u64*)((rcx + 0xADDR)) = 0;
    *(u64*)((rcx + 8)) = "bad allocation";
    *(u64*)(rcx) = "`'";
    rax = rcx;
    return;
}
