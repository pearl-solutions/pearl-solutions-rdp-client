/* Headers used to generate the FreeRDP bindings (see build.rs). */
#include <freerdp/freerdp.h>
#include <freerdp/client.h>
#include <freerdp/codecs.h>
#include <freerdp/codec/color.h>
#include <freerdp/gdi/gdi.h>
#include <freerdp/gdi/gfx.h>
#include <freerdp/graphics.h>
#include <freerdp/input.h>
#include <freerdp/settings.h>
#include <freerdp/error.h>
#include <freerdp/event.h>
#include <freerdp/client/disp.h>
#include <freerdp/client/cliprdr.h>
#include <freerdp/client/rdpgfx.h>
#include <freerdp/channels/cliprdr.h>
#include <freerdp/channels/rdpgfx.h>
#include <winpr/collections.h>
#include <winpr/winsock.h>
#include <winpr/synch.h>
#include <winpr/handle.h>
#include <winpr/wlog.h>

/* VERIFY_CERT_FLAG_* are macros before FreeRDP 3.34 and enumerators of
 * RDP_VERIFY_CERT_FLAG since then; bindgen only exports the macro form as a
 * constant. Re-export the flags the engine needs so both forms bind. */
static const uint32_t RM_VERIFY_CERT_FLAG_MISMATCH = VERIFY_CERT_FLAG_MISMATCH;
static const uint32_t RM_VERIFY_CERT_FLAG_GATEWAY = VERIFY_CERT_FLAG_GATEWAY;

/* On Windows winpr uses the SDK definition of WAIT_FAILED, a cast macro
 * ((DWORD)0xFFFFFFFF) that bindgen does not export. */
static const uint32_t RM_WAIT_FAILED = WAIT_FAILED;
