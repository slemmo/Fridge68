// C interface of the Fridge68 engine. Implemented in crates/fridge-ffi/src/lib.rs.
#ifndef FRIDGE_H
#define FRIDGE_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define FRIDGE_WIDTH 512
#define FRIDGE_HEIGHT 342
#define FRIDGE_AUDIO_RATE (7833600.0 / 352.0)

typedef struct FridgeSession FridgeSession;

typedef struct {
    const char *path;             // a disk image, or a folder to show as a disk
    uint32_t scsi_id;
    bool read_only;
} FridgeHardDisk;

typedef struct {
    const char *rom;
    uint32_t ram_kb;              // 1024, 2048, 2560 or 4096
    uint32_t floppy_drives;       // 1 or 2
    const FridgeHardDisk *hard_disks;
    size_t hard_disk_count;
    const char *pram;             // file for parameter RAM, or NULL
    uint32_t clock;               // seconds since 1904, local time
    // Moves something the Mac deleted from a folder to the Trash, and says if
    // that worked. Called on the engine's thread. NULL deletes it for good.
    bool (*trash)(const char *path);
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
} FridgeStatus;

typedef enum { FridgeSpeedExact = 0, FridgeSpeedUnlimited = 1 } FridgeSpeed;

// Start a Mac. Returns NULL and a message in `error` on failure.
FridgeSession *fridge_start(const FridgeConfig *config, char *error, size_t error_size);
// Stop it and save its disks.
void fridge_stop(FridgeSession *session);

void fridge_key(FridgeSession *, uint8_t code, bool down); // Mac virtual key code
void fridge_release_keys(FridgeSession *);
void fridge_mouse(FridgeSession *, int32_t dx, int32_t dy);
void fridge_button(FridgeSession *, bool down);
void fridge_reset(FridgeSession *);
void fridge_interrupt(FridgeSession *, bool down);
void fridge_pause(FridgeSession *, bool paused);
void fridge_speed(FridgeSession *, uint32_t speed);
// Queues the disk if the drive is occupied.
void fridge_insert(FridgeSession *, uint32_t drive, const char *path, bool read_only);
void fridge_eject(FridgeSession *, uint32_t drive);

// Copy the picture, one byte per pixel (0 or 255), if it is newer than `seen`.
// `pixels` holds FRIDGE_WIDTH * FRIDGE_HEIGHT bytes. Returns the frame number.
uint64_t fridge_frame(FridgeSession *, uint64_t seen, uint8_t *pixels);
// Mono sound at FRIDGE_AUDIO_RATE. May be called from the audio thread.
void fridge_audio(FridgeSession *, int16_t *samples, size_t count);
FridgeStatus fridge_status(FridgeSession *);
// Path of the image in a drive. False if the drive is empty.
bool fridge_disk(FridgeSession *, uint32_t drive, char *path, size_t size);
// The next message for the user. False if there is none.
bool fridge_message(FridgeSession *, char *text, size_t size);

// Name the ROM in `text`, or say what is wrong with it and return false.
bool fridge_check_rom(const char *path, char *text, size_t size);
// Create an empty image. Fails if the file exists.
bool fridge_create_image(const char *path, uint64_t bytes, char *error, size_t error_size);

#endif
