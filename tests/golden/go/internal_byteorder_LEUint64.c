void internal/byteorder.LEUint64_l1(void) {
    if (rbx <= 7) {
        runtime.panicBounds(rcx, rdx, r8, r9);
    }
    rax = *(u64*)(rax);
    return;
}
