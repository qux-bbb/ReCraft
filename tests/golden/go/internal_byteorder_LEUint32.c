// L1 structure recovery (3 blocks)
void internal/byteorder.LEUint32_l1(void) {
    if (rbx <= 3) {
        runtime.panicBounds(rcx, rdx, r8, r9);
    }
    eax = *(u32*)(rax);
    return;
}
