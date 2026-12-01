/* Headers used to generate the FreeRDP bindings (see build.rs). */
#include <freerdp/freerdp.h>
#include <freerdp/client.h>
#include <freerdp/gdi/gdi.h>
#include <freerdp/input.h>
#include <freerdp/settings.h>
#include <freerdp/error.h>
#include <winpr/synch.h>
#include <winpr/handle.h>
#include <winpr/wlog.h>

/* VERIFY_CERT_FLAG_* are macros before FreeRDP 3.34 and enumerators of
 * RDP_VERIFY_CERT_FLAG since then; bindgen only exports the macro form as a
 * constant. Re-export the flags the engine needs so both forms bind. */
static const uint32_t RM_VERIFY_CERT_FLAG_MISMATCH = VERIFY_CERT_FLAG_MISMATCH;
