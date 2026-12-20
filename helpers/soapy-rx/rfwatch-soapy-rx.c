/*
 * rfwatch-soapy-rx: receive IQ from any SoapySDR device and write it to stdout.
 *
 * RFWatch starts and supervises this helper for `sdr.source = "soapy"`
 * (decision 24), as it does `rtl_tcp`: a driver crash or a hung USB transfer
 * kills this process, not the monitor, and the Rust workspace stays free of FFI.
 *
 * RECEIVE ONLY (NFR-1). This program opens one RX stream and nothing else. Every
 * direction argument is RFW_RX; it never sets up a TX stream, never writes to a
 * stream, and never touches TX gains, frequencies or antennas. Two checks keep it
 * that way: scripts/check-soapy-rx-only.sh (source and linked symbols, run in the
 * image build) and a cargo test that reads this file.
 *
 * Output on stdout: one ASCII header line, then raw interleaved IQ samples.
 *   RFWSOAPY1<TAB>key=value<TAB>...<LF>
 * Keys: format (cu8|cs8|cs16|cf32), full_scale, driver, hardware, rate, freq,
 * gain (dB, or "agc"), antenna, bandwidth. Values never contain TAB or LF.
 * cs16 is left-justified here when the driver reports a smaller full scale
 * (e.g. 12-bit 2048), so 32768 always means full scale downstream (#20).
 * Logs go to stderr. Exit codes: 0 stopped by a signal, 1 usage, 2 device or
 * setup error, 3 stream error (unplugged), 4 stdout closed.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <math.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include <SoapySDR/Device.h>
#include <SoapySDR/Formats.h>
#include <SoapySDR/Logger.h>
#include <SoapySDR/Types.h>
#include <SoapySDR/Version.h>

/* The only direction this program ever uses. */
#define RFW_RX SOAPY_SDR_RX

#define RFW_VERSION "1"
#define MAX_PAIRS 16
#define BUF_BYTES 32768 /* RFWatch's chunk size; whole samples of every format */

struct pair {
    const char *key;
    const char *value;
};

struct opts {
    const char *args;
    double rate;
    double freq;
    double ppm;
    int has_gain;
    double gain;
    struct pair gains[MAX_PAIRS];
    size_t n_gains;
    struct pair settings[MAX_PAIRS];
    size_t n_settings;
    const char *antenna;
    double bandwidth;
    const char *format;
    size_t channel;
};

static volatile sig_atomic_t stop;

static void on_signal(int sig)
{
    (void)sig;
    stop = 1;
}

static void usage(FILE *f)
{
    fprintf(f,
            "rfwatch-soapy-rx " RFW_VERSION " (SoapySDR %s): receive-only IQ to stdout\n"
            "usage: rfwatch-soapy-rx --rate HZ --freq HZ [options]\n"
            "  --args STR          SoapySDR device string (e.g. driver=sdrplay,serial=...)\n"
            "  --rate HZ           sample rate\n"
            "  --freq HZ           centre frequency\n"
            "  --ppm N             frequency correction (if the device supports it)\n"
            "  --gain DB           overall gain; omitted = AGC\n"
            "  --gain-element N=DB per-element gain (repeatable, overrides --gain)\n"
            "  --antenna NAME      RX antenna port\n"
            "  --bandwidth HZ      analog bandwidth (0 = driver default)\n"
            "  --setting K=V       device setting (repeatable)\n"
            "  --format F          auto|cu8|cs8|cs16|cf32 (default auto)\n"
            "  --channel N         RX channel (default 0)\n",
            SoapySDR_getLibVersion());
}

static int parse_double(const char *s, double *out)
{
    char *end;
    errno = 0;
    double v = strtod(s, &end);
    if (errno != 0 || end == s || *end != '\0' || !isfinite(v))
        return -1;
    *out = v;
    return 0;
}

static int parse_pair(char *s, struct pair *p)
{
    char *eq = strchr(s, '=');
    if (eq == NULL || eq == s)
        return -1;
    *eq = '\0';
    p->key = s;
    p->value = eq + 1;
    return 0;
}

static int parse_args(int argc, char **argv, struct opts *o)
{
    memset(o, 0, sizeof *o);
    o->args = "";
    o->format = "auto";
    o->rate = NAN;
    o->freq = NAN;
    for (int i = 1; i < argc; i++) {
        const char *a = argv[i];
        if (strcmp(a, "-h") == 0 || strcmp(a, "--help") == 0) {
            usage(stdout);
            exit(0);
        }
        if (strcmp(a, "--version") == 0) {
            printf("rfwatch-soapy-rx " RFW_VERSION " (SoapySDR %s)\n", SoapySDR_getLibVersion());
            exit(0);
        }
        if (i + 1 >= argc) {
            fprintf(stderr, "rfwatch-soapy-rx: %s needs a value\n", a);
            return -1;
        }
        char *v = argv[++i];
        double d;
        if (strcmp(a, "--args") == 0) {
            o->args = v;
        } else if (strcmp(a, "--rate") == 0 && parse_double(v, &d) == 0 && d > 0) {
            o->rate = d;
        } else if (strcmp(a, "--freq") == 0 && parse_double(v, &d) == 0 && d > 0) {
            o->freq = d;
        } else if (strcmp(a, "--ppm") == 0 && parse_double(v, &d) == 0) {
            o->ppm = d;
        } else if (strcmp(a, "--gain") == 0 && parse_double(v, &d) == 0) {
            o->has_gain = 1;
            o->gain = d;
        } else if (strcmp(a, "--gain-element") == 0 && o->n_gains < MAX_PAIRS &&
                   parse_pair(v, &o->gains[o->n_gains]) == 0 &&
                   parse_double(o->gains[o->n_gains].value, &d) == 0) {
            o->n_gains++;
        } else if (strcmp(a, "--setting") == 0 && o->n_settings < MAX_PAIRS &&
                   parse_pair(v, &o->settings[o->n_settings]) == 0) {
            o->n_settings++;
        } else if (strcmp(a, "--antenna") == 0) {
            o->antenna = v;
        } else if (strcmp(a, "--bandwidth") == 0 && parse_double(v, &d) == 0 && d >= 0) {
            o->bandwidth = d;
        } else if (strcmp(a, "--format") == 0) {
            o->format = v;
        } else if (strcmp(a, "--channel") == 0 && parse_double(v, &d) == 0 && d >= 0 && d < 64) {
            o->channel = (size_t)d;
        } else {
            fprintf(stderr, "rfwatch-soapy-rx: bad option %s %s\n", a, v);
            return -1;
        }
    }
    if (isnan(o->rate) || isnan(o->freq)) {
        fprintf(stderr, "rfwatch-soapy-rx: --rate and --freq are required\n");
        return -1;
    }
    return 0;
}

/* RFWatch format name <-> SoapySDR format string. */
static const char *soapy_format(const char *f)
{
    if (strcmp(f, "cu8") == 0)
        return SOAPY_SDR_CU8;
    if (strcmp(f, "cs8") == 0)
        return SOAPY_SDR_CS8;
    if (strcmp(f, "cs16") == 0)
        return SOAPY_SDR_CS16;
    if (strcmp(f, "cf32") == 0)
        return SOAPY_SDR_CF32;
    return NULL;
}

static const char *rfw_format(const char *soapy)
{
    if (strcmp(soapy, SOAPY_SDR_CU8) == 0)
        return "cu8";
    if (strcmp(soapy, SOAPY_SDR_CS8) == 0)
        return "cs8";
    if (strcmp(soapy, SOAPY_SDR_CS16) == 0)
        return "cs16";
    if (strcmp(soapy, SOAPY_SDR_CF32) == 0)
        return "cf32";
    return NULL;
}

static int listed(char **list, size_t n, const char *s)
{
    for (size_t i = 0; i < n; i++)
        if (strcmp(list[i], s) == 0)
            return 1;
    return 0;
}

/* Header values: no TAB/LF/CR. */
static void clean(char *s)
{
    for (; *s; s++)
        if (*s == '\t' || *s == '\n' || *s == '\r')
            *s = ' ';
}

static int write_all(const void *buf, size_t len)
{
    const uint8_t *p = buf;
    while (len > 0) {
        ssize_t n = write(STDOUT_FILENO, p, len);
        if (n < 0) {
            if (errno == EINTR) {
                if (stop)
                    return -1;
                continue;
            }
            return -1;
        }
        p += n;
        len -= (size_t)n;
    }
    return 0;
}

#define CHECK(call, what)                                                                          \
    do {                                                                                           \
        int rc_ = (call);                                                                          \
        if (rc_ != 0) {                                                                            \
            fprintf(stderr, "rfwatch-soapy-rx: %s failed (%d): %s\n", what, rc_,                   \
                    SoapySDRDevice_lastError());                                                   \
            goto fail;                                                                             \
        }                                                                                          \
    } while (0)

int main(int argc, char **argv)
{
    struct opts o;
    if (parse_args(argc, argv, &o) != 0) {
        usage(stderr);
        return 1;
    }
    if (strcmp(o.format, "auto") != 0 && soapy_format(o.format) == NULL) {
        fprintf(stderr, "rfwatch-soapy-rx: --format must be auto, cu8, cs8, cs16 or cf32\n");
        return 1;
    }

    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_signal;
    sigaction(SIGINT, &sa, NULL);
    sigaction(SIGTERM, &sa, NULL);
    /* A closed stdout shows up as EPIPE: close the device cleanly instead of dying. */
    signal(SIGPIPE, SIG_IGN);

    int ret = 2;
    SoapySDRStream *stream = NULL;
    char *driver = NULL, *hardware = NULL, *antenna = NULL, *native = NULL;
    char **formats = NULL;
    size_t n_formats = 0;
    void *buf = NULL;

    SoapySDRKwargs kw = SoapySDRKwargs_fromString(o.args);
    SoapySDRDevice *dev = SoapySDRDevice_make(&kw);
    SoapySDRKwargs_clear(&kw);
    if (dev == NULL) {
        fprintf(stderr, "rfwatch-soapy-rx: no device for '%s': %s\n", o.args,
                SoapySDRDevice_lastError());
        return 2;
    }
    driver = SoapySDRDevice_getDriverKey(dev);
    hardware = SoapySDRDevice_getHardwareKey(dev);
    size_t n_rx = SoapySDRDevice_getNumChannels(dev, RFW_RX);
    if (o.channel >= n_rx) {
        fprintf(stderr, "rfwatch-soapy-rx: %s has %zu RX channel(s); channel %zu not available\n",
                driver ? driver : "device", n_rx, o.channel);
        goto fail;
    }
    const size_t ch = o.channel;

    for (size_t i = 0; i < o.n_settings; i++)
        CHECK(SoapySDRDevice_writeSetting(dev, o.settings[i].key, o.settings[i].value),
              "writeSetting");
    if (o.antenna != NULL && o.antenna[0] != '\0')
        CHECK(SoapySDRDevice_setAntenna(dev, RFW_RX, ch, o.antenna), "setAntenna");
    CHECK(SoapySDRDevice_setSampleRate(dev, RFW_RX, ch, o.rate), "setSampleRate");
    if (o.bandwidth > 0)
        CHECK(SoapySDRDevice_setBandwidth(dev, RFW_RX, ch, o.bandwidth), "setBandwidth");
    if (o.ppm != 0) {
        if (SoapySDRDevice_hasFrequencyCorrection(dev, RFW_RX, ch))
            CHECK(SoapySDRDevice_setFrequencyCorrection(dev, RFW_RX, ch, o.ppm),
                  "setFrequencyCorrection");
        else
            fprintf(stderr, "rfwatch-soapy-rx: warning: no frequency correction on %s; "
                            "ppm ignored\n", driver);
    }
    CHECK(SoapySDRDevice_setFrequency(dev, RFW_RX, ch, o.freq, NULL), "setFrequency");

    int manual = o.has_gain || o.n_gains > 0;
    if (SoapySDRDevice_hasGainMode(dev, RFW_RX, ch))
        CHECK(SoapySDRDevice_setGainMode(dev, RFW_RX, ch, !manual), "setGainMode");
    else if (!manual)
        fprintf(stderr, "rfwatch-soapy-rx: warning: %s has no AGC; using its default gain\n",
                driver);
    if (o.has_gain) {
        SoapySDRRange r = SoapySDRDevice_getGainRange(dev, RFW_RX, ch);
        double g = o.gain;
        if (r.maximum > r.minimum && (g < r.minimum || g > r.maximum)) {
            g = g < r.minimum ? r.minimum : r.maximum;
            fprintf(stderr, "rfwatch-soapy-rx: warning: gain %g dB outside %g..%g; using %g\n",
                    o.gain, r.minimum, r.maximum, g);
        }
        CHECK(SoapySDRDevice_setGain(dev, RFW_RX, ch, g), "setGain");
    }
    if (o.n_gains > 0) {
        size_t n_el = 0;
        char **el = SoapySDRDevice_listGains(dev, RFW_RX, ch, &n_el);
        for (size_t i = 0; i < o.n_gains; i++) {
            if (!listed(el, n_el, o.gains[i].key)) {
                fprintf(stderr, "rfwatch-soapy-rx: %s has no gain element '%s'; it has:",
                        driver, o.gains[i].key);
                for (size_t j = 0; j < n_el; j++)
                    fprintf(stderr, " %s", el[j]);
                fprintf(stderr, "\n");
                SoapySDRStrings_clear(&el, n_el);
                goto fail;
            }
            CHECK(SoapySDRDevice_setGainElement(dev, RFW_RX, ch, o.gains[i].key,
                                                strtod(o.gains[i].value, NULL)),
                  "setGainElement");
        }
        SoapySDRStrings_clear(&el, n_el);
    }

    /* Stream format: as requested, or the native one if RFWatch can read it. */
    double full_scale = 0;
    native = SoapySDRDevice_getNativeStreamFormat(dev, RFW_RX, ch, &full_scale);
    formats = SoapySDRDevice_getStreamFormats(dev, RFW_RX, ch, &n_formats);
    const char *fmt = NULL;
    if (strcmp(o.format, "auto") != 0) {
        fmt = soapy_format(o.format);
        if (!listed(formats, n_formats, fmt)) {
            fprintf(stderr, "rfwatch-soapy-rx: %s does not stream %s; it offers:", driver, fmt);
            for (size_t j = 0; j < n_formats; j++)
                fprintf(stderr, " %s", formats[j]);
            fprintf(stderr, "\n");
            goto fail;
        }
    } else if (native != NULL && rfw_format(native) != NULL) {
        fmt = native;
    } else if (listed(formats, n_formats, SOAPY_SDR_CS16)) {
        fmt = SOAPY_SDR_CS16;
    } else {
        fmt = SOAPY_SDR_CF32;
    }
    /* Left-justify narrow cs16 (e.g. 12-bit Pluto, full scale 2048). */
    int shift = 0;
    if (strcmp(fmt, SOAPY_SDR_CS16) == 0 && native != NULL &&
        strcmp(native, SOAPY_SDR_CS16) == 0 && full_scale >= 128 && full_scale < 32767) {
        while ((full_scale * (double)(1 << (shift + 1))) <= 32768.0)
            shift++;
    }
    double out_scale = full_scale;
    if (strcmp(fmt, SOAPY_SDR_CS16) == 0)
        out_scale = shift > 0 ? full_scale * (double)(1 << shift) : 32768;
    else if (strcmp(fmt, SOAPY_SDR_CS8) == 0 || strcmp(fmt, SOAPY_SDR_CU8) == 0)
        out_scale = 128;
    else if (strcmp(fmt, SOAPY_SDR_CF32) == 0)
        out_scale = 1;

    stream = SoapySDRDevice_setupStream(dev, RFW_RX, fmt, &ch, 1, NULL);
    if (stream == NULL) {
        fprintf(stderr, "rfwatch-soapy-rx: setupStream(RX, %s) failed: %s\n", fmt,
                SoapySDRDevice_lastError());
        goto fail;
    }
    CHECK(SoapySDRDevice_activateStream(dev, stream, 0, 0, 0), "activateStream");

    double rate = SoapySDRDevice_getSampleRate(dev, RFW_RX, ch);
    double freq = SoapySDRDevice_getFrequency(dev, RFW_RX, ch);
    double bw = SoapySDRDevice_getBandwidth(dev, RFW_RX, ch);
    antenna = SoapySDRDevice_getAntenna(dev, RFW_RX, ch);
    char gain[32];
    if (manual)
        snprintf(gain, sizeof gain, "%.1f", SoapySDRDevice_getGain(dev, RFW_RX, ch));
    else
        snprintf(gain, sizeof gain, "agc");
    if (driver)
        clean(driver);
    if (hardware)
        clean(hardware);
    if (antenna)
        clean(antenna);
    char header[1024];
    int hn = snprintf(header, sizeof header,
                      "RFWSOAPY1\tformat=%s\tfull_scale=%.0f\tdriver=%s\thardware=%s\trate=%.0f"
                      "\tfreq=%.0f\tgain=%s\tantenna=%s\tbandwidth=%.0f\n",
                      rfw_format(fmt), out_scale, driver ? driver : "", hardware ? hardware : "",
                      rate, freq, gain, antenna ? antenna : "", bw);
    if (hn < 0 || (size_t)hn >= sizeof header) {
        fprintf(stderr, "rfwatch-soapy-rx: header too long\n");
        goto fail;
    }
    if (fabs(rate - o.rate) > 0.5)
        fprintf(stderr, "rfwatch-soapy-rx: warning: asked for %.0f S/s, device runs %.0f S/s\n",
                o.rate, rate);
    fprintf(stderr, "rfwatch-soapy-rx: streaming %s", header + strlen("RFWSOAPY1\t"));
    if (write_all(header, (size_t)hn) != 0) {
        ret = stop ? 0 : 4;
        goto done;
    }

    const size_t bps = strcmp(fmt, SOAPY_SDR_CS16) == 0  ? 4
                       : strcmp(fmt, SOAPY_SDR_CF32) == 0 ? 8
                                                          : 2;
    const size_t elems = BUF_BYTES / bps;
    buf = malloc(BUF_BYTES);
    if (buf == NULL)
        goto fail;
    unsigned long overflows = 0;
    while (!stop) {
        void *buffs[1] = {buf};
        int flags = 0;
        long long t = 0;
        int n = SoapySDRDevice_readStream(dev, stream, buffs, elems, &flags, &t, 1000000);
        if (n == SOAPY_SDR_TIMEOUT)
            continue;
        if (n == SOAPY_SDR_OVERFLOW) {
            overflows++;
            if ((overflows & (overflows - 1)) == 0) /* log the 1st, 2nd, 4th, 8th, ... */
                fprintf(stderr, "rfwatch-soapy-rx: overflow (%lu so far)\n", overflows);
            continue;
        }
        if (n < 0) {
            if (stop)
                break;
            fprintf(stderr, "rfwatch-soapy-rx: readStream error %d (%s)\n", n,
                    SoapySDR_errToStr(n));
            ret = 3;
            goto done;
        }
        if (shift > 0) {
            int16_t *s = buf;
            for (size_t i = 0; i < (size_t)n * 2; i++)
                s[i] = (int16_t)(s[i] * (1 << shift));
        }
        if (write_all(buf, (size_t)n * bps) != 0) {
            ret = stop ? 0 : 4;
            goto done;
        }
    }
    ret = 0;
    goto done;

fail:
    ret = 2;
done:
    if (stream != NULL) {
        SoapySDRDevice_deactivateStream(dev, stream, 0, 0);
        SoapySDRDevice_closeStream(dev, stream);
    }
    free(buf);
    if (formats)
        SoapySDRStrings_clear(&formats, n_formats);
    SoapySDR_free(native);
    SoapySDR_free(antenna);
    SoapySDR_free(driver);
    SoapySDR_free(hardware);
    SoapySDRDevice_unmake(dev);
    return ret;
}
