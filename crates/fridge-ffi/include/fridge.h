// C interface of the Fridge68 engine. Implemented in crates/fridge-ffi/src/lib.rs.
#ifndef FRIDGE_H
#define FRIDGE_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define FRIDGE_MAX_WIDTH 2560
#define FRIDGE_MAX_HEIGHT 1440
#define FRIDGE_AUDIO_RATE (7833600.0 / 352.0)

typedef struct FridgeSession FridgeSession;

typedef enum {
    FridgeModelPlus = 1,
    FridgeModelSE30 = 2,
    FridgeModelIIci = 3,
    FridgeModelQuadra800 = 4,
    FridgeModelSE = 5,
    FridgeModelSEFDHD = 6,
    FridgeModelClassic = 7,
    FridgeModelIIsi = 8,
    FridgeModelQuadra700 = 9,
    FridgeModelQuadra605 = 10,
    FridgeModelQuadra840av = 11,
    FridgeModelII = 12,
    FridgeModelPowerMac6100 = 13,
} FridgeModel;

typedef enum {
    // Changes its size when the Mac asks for it.
    FridgeMonitorMultipleScan = 0,
    FridgeMonitorRGB13 = 1,       // 640 x 480
    FridgeMonitorRGB12 = 2,       // 512 x 384
    FridgeMonitorRGB16 = 3,       // 832 x 624
    FridgeMonitorRGB19 = 4,       // 1024 x 768
    FridgeMonitorRGB21 = 5,       // 1152 x 870
    FridgeMonitorPortrait = 6,    // 640 x 870, grays
    // Fridge68's own graphics card in a slot, in place of the built-in video.
    // Up to 2560 x 1440 in all depths. Also for the IIci and IIsi. The
    // Macintosh II always has it.
    FridgeMonitorCard = 7,
} FridgeMonitor;

typedef struct {
    const char *path;             // a disk image, or a folder to show as a disk
    uint32_t scsi_id;
    bool read_only;
} FridgeHardDisk;

typedef struct {
    const char *rom;              // decides which Mac it is
    uint32_t ram_kb;              // one of fridge_ram_sizes
    uint32_t floppy_drives;       // 1 or 2
    const FridgeHardDisk *hard_disks;
    size_t hard_disk_count;
    const char *pram;             // file for parameter RAM, or NULL
    uint32_t clock;               // seconds since 1904, local time
    // Moves something the Mac deleted from a folder to the Trash, and says if
    // that worked. Called on the engine's thread. NULL deletes it for good.
    bool (*trash)(const char *path);
    int32_t cd_id;                // SCSI ID of a CD-ROM drive, or -1 for none
    // Connect the Ethernet port to the network, through ordinary sockets of
    // this app. Does nothing for a Mac that has no such port.
    bool network;
    FridgeMonitor monitor;        // for the Macs with a choice, the Quadras
    // The floating-point unit of the IIsi (a 68882) and the Quadra 605 (a full
    // 68040): 1 with, -1 without, 0 as the engine has it. Others ignore it.
    int32_t fpu;
    // A saved state to go on from, or NULL. Everything else here has to be as it
    // was then, and the disks too: see fridge_restore_disks.
    const char *state;
    // Wait while the Mac tests its memory behind a black screen after power-on,
    // as long as it took then. Otherwise the whole Mac runs as fast as it can
    // until something shows. The Mac can't tell the difference.
    bool full_test;
} FridgeConfig;

typedef struct {
    uint8_t present, motor, track, waiting;
} FridgeDriveStatus;

typedef struct {
    float speed_percent;          // 100 is the original speed
    float mips;
    uint64_t hd_activity;         // changes with every hard disk command
    FridgeDriveStatus drives[2];
    uint8_t paused, halted;
    uint8_t powered_off;          // the Mac has switched itself off
    uint8_t cd_waiting;           // a disc waits for the CD-ROM drive
    float acceleration;           // how many times as fast the processor runs
    uint8_t testing;              // nothing has shown on the screen since power-on
} FridgeStatus;

typedef enum {
    FridgeSpeedExact = 0,
    FridgeSpeedUnlimited = 1,   // the whole Mac, without sound
    FridgeSpeedAccelerated = 2, // only the processor
} FridgeSpeed;

// Start a Mac. Returns NULL and a message in `error` on failure.
FridgeSession *fridge_start(const FridgeConfig *config, char *error, size_t error_size);
// Stop it and save its disks.
void fridge_stop(FridgeSession *session);

void fridge_key(FridgeSession *, uint8_t code, bool down); // Mac virtual key code
void fridge_release_keys(FridgeSession *);
void fridge_mouse(FridgeSession *, int32_t dx, int32_t dy);
// Put the pointer at a place on the main screen instead. Works with Mac OS, and
// does nothing before it runs.
void fridge_point(FridgeSession *, int32_t x, int32_t y);
// Type text into Mac OS. It is in Mac OS Roman, with a carriage return after each
// line. Pressing a key ends it early.
void fridge_type(FridgeSession *, const uint8_t *text, size_t size);
// The text that was last copied in Mac OS, in the same form. Returns its number,
// 0 if there is none, and copies it if the number is not `seen`.
uint64_t fridge_clipboard(FridgeSession *, uint64_t seen, uint8_t *text, size_t room, size_t *size);
void fridge_button(FridgeSession *, bool down);
void fridge_reset(FridgeSession *);
void fridge_interrupt(FridgeSession *, bool down);
void fridge_pause(FridgeSession *, bool paused);
void fridge_speed(FridgeSession *, uint32_t speed);
// Queues the disk if the drive is occupied.
void fridge_insert(FridgeSession *, uint32_t drive, const char *path, bool read_only);
void fridge_eject(FridgeSession *, uint32_t drive);
// A disc image for the CD-ROM drive: one data track, 2048 bytes for each sector.
void fridge_insert_cd(FridgeSession *, const char *path);
void fridge_eject_cd(FridgeSession *);

// The next picture for the video input of the Quadra 840AV: blue, green, red and
// an unused byte for each pixel, of any size. What is not 4:3 is cut off at the
// sides if `fill`, or else gets black bars. NULL pulls the plug. Copies the
// pixels, and may be called from any thread.
void fridge_video(FridgeSession *, const uint8_t *pixels, uint32_t width, uint32_t height, size_t row_bytes, bool fill);
// Sound for the sound input of the Quadra 840AV and Power Mac 6100: 48000 samples
// in a second, one channel. The first call plugs it in, and NULL pulls the plug. Copies the
// samples, and may be called from any thread.
void fridge_sound_in(FridgeSession *, const int16_t *samples, size_t count);
// A moving test picture instead of fridge_video.
void fridge_test_video(FridgeSession *);

// Copy the picture if it is newer than `seen`: red, green, blue and opacity bytes
// for each pixel, rows without gaps. `pixels` has room for the largest picture.
// Returns the frame number, 0 before the first.
uint64_t fridge_frame(FridgeSession *, uint64_t seen, uint8_t *pixels, uint32_t *width, uint32_t *height);
// Mono sound at FRIDGE_AUDIO_RATE. May be called from the audio thread.
void fridge_audio(FridgeSession *, int16_t *samples, size_t count);
FridgeStatus fridge_status(FridgeSession *);
// Path of the image in a drive. False if the drive is empty.
bool fridge_disk(FridgeSession *, uint32_t drive, char *path, size_t size);
// The same for the CD-ROM drive.
bool fridge_cd(FridgeSession *, char *path, size_t size);
// The next message for the user. False if there is none.
bool fridge_message(FridgeSession *, char *text, size_t size);

// Save the running Mac as the folder `path`, in place of an older state there.
// It holds copies of the disks too, and `settings` as the file "settings", for
// the app. An app may add a "picture.png". Waits until all is written, so don't
// call it from the main thread.
bool fridge_save_state(FridgeSession *, const char *path, const uint8_t *settings, size_t settings_size, char *error,
                       size_t error_size);
// How many disk images have changed since the state was saved, with their paths in
// lines. Or -1 with what is wrong with the state.
int32_t fridge_state_changes(const char *path, char *text, size_t size);
// Put those back as they were. With `keep`, what they are now stays next to them,
// as "Name (newer)". No session may be using them.
bool fridge_restore_disks(const char *path, bool keep, char *error, size_t error_size);
// Delete a state with its copies of disks.
bool fridge_remove_state(const char *path, char *error, size_t error_size);

// Name the ROM in `text` and return its FridgeModel, or say what is wrong with it
// and return 0.
uint32_t fridge_check_rom(const char *path, char *text, size_t size);
// The memory sizes a model takes, in KB.
const uint32_t *fridge_ram_sizes(uint32_t model, size_t *count);
// Create an empty image. Fails if the file exists.
bool fridge_create_image(const char *path, uint64_t bytes, char *error, size_t error_size);

#endif
