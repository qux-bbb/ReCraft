void indirect_l1(void) {
    eax = edx;
    r9 = rcx;
    ecx = eax;
    edx = r8d;
    __asm("jmp r9");
}
