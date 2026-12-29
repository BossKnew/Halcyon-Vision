// SPDX-License-Identifier: LicenseRef-AGPL-3.0-only-OpenSSL
// Only direct connections are built. No PSN session broker, STUN lists,
// UPnP, curl or certificate preflight requests in the streaming process.
#include <chiaki/remote/holepunch.h>

ChiakiErrorCode chiaki_aia_init(void) { return CHIAKI_ERR_SUCCESS; }
void chiaki_holepunch_session_fini(ChiakiHolepunchSession s) {}
chiaki_socket_t *chiaki_get_holepunch_sock(ChiakiHolepunchSession s, ChiakiHolepunchPortType type) { return NULL; }
ChiakiHolepunchRegistInfo chiaki_get_regist_info(ChiakiHolepunchSession s) {
    ChiakiHolepunchRegistInfo empty = {0};
    return empty;
}
ChiakiErrorCode holepunch_session_create_offer(ChiakiHolepunchSession s) { return CHIAKI_ERR_UNINITIALIZED; }
ChiakiErrorCode chiaki_holepunch_session_punch_hole(ChiakiHolepunchSession s, ChiakiHolepunchPortType type) { return CHIAKI_ERR_UNINITIALIZED; }
void chiaki_get_ps_selected_addr(ChiakiHolepunchSession s, char *addr) { addr[0] = 0; }
uint16_t chiaki_get_ps_ctrl_port(ChiakiHolepunchSession s) { return 0; }
