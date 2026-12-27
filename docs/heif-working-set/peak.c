/* Peak resident memory of one heif_decode_image call, in bytes a pixel.
 *
 * Usage: peak FILE OUTPUT, where OUTPUT is rgba8, rgb8, rgb16 or rgba16 (libheif's
 * interleaved RGB chromas, the 16-bit ones little-endian), planar (planar RGB at
 * the image's depth) or native (the image's preferred colorspace and chroma, with
 * no RGB conversion). PEAK_WARM=1 decodes and releases the image once before the
 * measured decode; PEAK_NO_THP=1 turns transparent huge pages off for the process.
 *
 * It reads the file, resets the process's peak resident set by writing 5 to
 * /proc/self/clear_refs, decodes the primary image and prints
 * (VmHWM - VmRSS before the decode) / pixels. The decoded image is still held
 * when VmHWM is read, so the figure counts libheif's output as well as its
 * working memory. Linux only. Builds against libheif 1.17 and later:
 *   cc -O2 -o peak peak.c $(pkg-config --cflags --libs libheif)
 */
#include <fcntl.h>
#include <libheif/heif.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <unistd.h>

static long status_bytes(const char *name) {
  FILE *file = fopen("/proc/self/status", "r");
  char line[256];
  long kib = -1;
  while (file && fgets(line, sizeof line, file)) {
    if (!strncmp(line, name, strlen(name))) {
      kib = atol(line + strlen(name));
      break;
    }
  }
  if (file) fclose(file);
  return kib * 1024;
}

int main(int argc, char **argv) {
  if (argc != 3) {
    fprintf(stderr, "usage: %s FILE rgba8|rgb8|rgb16|rgba16|planar|native\n", argv[0]);
    return 2;
  }
  if (getenv("PEAK_NO_THP")) prctl(PR_SET_THP_DISABLE, 1, 0, 0, 0);
  struct heif_context *context = heif_context_alloc();
  struct heif_error error = heif_context_read_from_file(context, argv[1], NULL);
  if (error.code) {
    fprintf(stderr, "%s\n", error.message);
    return 1;
  }
  struct heif_image_handle *handle;
  heif_context_get_primary_image_handle(context, &handle);
  enum heif_colorspace colorspace = heif_colorspace_RGB;
  enum heif_chroma chroma;
  if (!strcmp(argv[2], "rgba8")) chroma = heif_chroma_interleaved_RGBA;
  else if (!strcmp(argv[2], "rgb8")) chroma = heif_chroma_interleaved_RGB;
  else if (!strcmp(argv[2], "rgb16")) chroma = heif_chroma_interleaved_RRGGBB_LE;
  else if (!strcmp(argv[2], "rgba16")) chroma = heif_chroma_interleaved_RRGGBBAA_LE;
  else if (!strcmp(argv[2], "planar")) chroma = heif_chroma_444;
  else heif_image_handle_get_preferred_decoding_colorspace(handle, &colorspace, &chroma);
  if (getenv("PEAK_WARM")) {
    /* Decode once and release it first, as a worker that has decoded before. */
    struct heif_image *warm;
    error = heif_decode_image(handle, &warm, colorspace, chroma, NULL);
    if (error.code) {
      fprintf(stderr, "%s\n", error.message);
      return 1;
    }
    heif_image_release(warm);
  }
  int clear = open("/proc/self/clear_refs", O_WRONLY);
  if (clear < 0 || write(clear, "5", 1) != 1) {
    perror("clear_refs");
    return 1;
  }
  close(clear);
  long before = status_bytes("VmRSS:");
  struct heif_image *image;
  error = heif_decode_image(handle, &image, colorspace, chroma, NULL);
  if (error.code) {
    fprintf(stderr, "%s\n", error.message);
    return 1;
  }
  long peak = status_bytes("VmHWM:");
  double pixels = (double)heif_image_handle_get_width(handle) * heif_image_handle_get_height(handle);
  printf("%.2f\n", (peak - before) / pixels);
  heif_image_release(image);
  heif_image_handle_release(handle);
  heif_context_free(context);
  return 0;
}
