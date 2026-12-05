/* Native CC2538 firmware: receive and answer one IEEE 802.15.4 request.
 * LabWired original synthetic fixture. No customer firmware.
 */
#include <stdint.h>
#define RF(off) (*(volatile uint32_t *)(0x40088000u+(off)))
#define DATA RF(0x828u)
#define STROBE RF(0x838u)
#define COUNT RF(0x66cu)
#define MAIL ((volatile uint32_t *)0x20000000u)
void Reset_Handler(void);
__attribute__((section(".vectors"),used))
const uintptr_t vectors[]={0x20008000u,(uintptr_t)Reset_Handler};
static void tx(uint8_t seq) {
    // Compressed PAN, extended destination and source, ACK requested.
    const uint8_t body[]={0x61,0xdc,seq,0xcd,0xab,
                          1,0,0,0,0,0,0,0,
                          2,0,0,0,0,0,0,0,
                          'p','o','n','g'};
    STROBE=0xee; // ISFLUSHTX (SWRU319C CSP immediate strobe)
    DATA=sizeof(body)+2;
    for(unsigned i=0;i<sizeof(body);i++) DATA=body[i];
    STROBE=0xe9; // ISTXON
}
void Reset_Handler(void) {
    MAIL[0]=0; MAIL[1]=0; MAIL[2]=0; MAIL[3]=0; MAIL[4]=0; MAIL[5]=0;
    RF(0x624)=0x60; // AUTOCRC + AUTOACK
    RF(0x5c8)=0xcd; RF(0x5cc)=0xab;
    RF(0x5a8)=2;
    RF(0x63c)=0x0b;
    STROBE=0xe3; // ISRXON
    MAIL[0]=0x52454144u;
    for(;;) {
        if(COUNT<28) continue;
        uint8_t packet[28];
        for(unsigned i=0;i<28;i++) packet[i]=(uint8_t)DATA;
        MAIL[1]++;
        MAIL[2]=packet[3]; MAIL[3]=packet[27];
        if(packet[0]!=27||packet[3]!=0x5a||
            packet[22]!='p'||packet[23]!='i'||packet[24]!='n'||packet[25]!='g'||!(packet[27]&0x80))
            {MAIL[0]=0x42414421u;for(;;){}}
        MAIL[4]=0x50494e47u;
        /* AUTOACK is sent by the modeled radio. Leave a guard interval
         * because its own ACK transmission is not exposed in the RF FSM. */
        for (volatile uint32_t i=0; i<5000; ++i) __asm__ volatile ("nop");
        tx(packet[3]);
        MAIL[5]=0x504f4e47u;
        MAIL[0]=0x50415353u;
        for(;;){}
    }
}

/* CC2538 CCA valid-image fields, as used by the clean-room boot ROM. */
__attribute__((section(".flashcca"),used))
const uint32_t cca[3]={0xffffffffu,0u,0x00200000u};
