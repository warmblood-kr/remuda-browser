#import <AVFoundation/AVFoundation.h>
#import <Speech/Speech.h>
#import <UIKit/UIKit.h>
#include <stdint.h>

extern void remuda_dictation_event(uint64_t token, int32_t status, const char *text);

static uint64_t active;
static AVAudioEngine *engine;
static SFSpeechAudioBufferRecognitionRequest *request;
static SFSpeechRecognitionTask *task;
static SFSpeechRecognizer *recognizer;
static NSString *transcript;
static NSLocale *recognitionLocale;
static id backgroundObserver;
static id interruptionObserver;
static BOOL audioActive;
static BOOL tapInstalled;
static BOOL finalizing;

static void cleanup(void) {
    active = 0;
    [engine stop];
    if (tapInstalled) {
        [engine.inputNode removeTapOnBus:0];
    }
    [request endAudio];
    [task cancel];
    engine = nil;
    recognizer = nil;
    request = nil;
    task = nil;
    transcript = nil;
    recognitionLocale = nil;
    tapInstalled = NO;
    finalizing = NO;
    if (audioActive) {
        [AVAudioSession.sharedInstance setActive:NO
                                   withOptions:AVAudioSessionSetActiveOptionNotifyOthersOnDeactivation
                                         error:nil];
        audioActive = NO;
    }
    if (backgroundObserver) {
        [NSNotificationCenter.defaultCenter removeObserver:backgroundObserver];
        backgroundObserver = nil;
    }
    if (interruptionObserver) {
        [NSNotificationCenter.defaultCenter removeObserver:interruptionObserver];
        interruptionObserver = nil;
    }
}

enum DictationStatus {
    DictationRecording = 0,
    DictationFinal = 1,
    DictationError = 2,
    DictationNoSpeech = 3,
    DictationPartial = 4,
};

static void complete(uint64_t token, int32_t status, NSString *text) {
    if (active != token) return;
    NSString *result = text ?: @"";
    cleanup();
    remuda_dictation_event(token, status, result.UTF8String);
}

void remuda_dictation_stop(uint64_t token) {
    if (active != token || finalizing) return;
    if (!engine) {
        complete(token, DictationError, @"Recording cancelled.");
        return;
    }
    finalizing = YES;
    [engine stop];
    [request endAudio];
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
        if (active == token) {
            complete(token, transcript.length ? DictationFinal : DictationNoSpeech, transcript.length ? transcript : @"No speech was recognized.");
        }
    });
}

static void record(uint64_t token) {
    recognizer = [[SFSpeechRecognizer alloc] initWithLocale:recognitionLocale];
    if (!recognizer.isAvailable || !recognizer.supportsOnDeviceRecognition) {
        complete(token, DictationError, @"On-device dictation is unavailable for the current language.");
        return;
    }
    AVAudioSession *audio = AVAudioSession.sharedInstance;
    NSError *error = nil;
    if (![audio setCategory:AVAudioSessionCategoryRecord mode:AVAudioSessionModeMeasurement options:0 error:&error]
        || ![audio setActive:YES error:&error]) {
        complete(token, DictationError, @"Could not start the microphone.");
        return;
    }
    audioActive = YES;
    engine = [[AVAudioEngine alloc] init];
    AVAudioInputNode *input = engine.inputNode;
    AVAudioFormat *format = [input outputFormatForBus:0];
    if (format.sampleRate <= 0 || format.channelCount == 0) {
        complete(token, DictationError, @"No microphone input is available.");
        return;
    }
    request = [[SFSpeechAudioBufferRecognitionRequest alloc] init];
    request.requiresOnDeviceRecognition = YES;
    request.shouldReportPartialResults = YES;
    request.taskHint = SFSpeechRecognitionTaskHintDictation;
    SFSpeechAudioBufferRecognitionRequest *capture = request;
    [input installTapOnBus:0 bufferSize:1024 format:format block:^(AVAudioPCMBuffer *buffer, AVAudioTime *time) {
        (void)time;
        [capture appendAudioPCMBuffer:buffer];
    }];
    tapInstalled = YES;
    task = [recognizer recognitionTaskWithRequest:request resultHandler:^(SFSpeechRecognitionResult *result, NSError *failure) {
        dispatch_async(dispatch_get_main_queue(), ^{
            if (active != token) return;
            NSString *hypothesis = result.bestTranscription.formattedString;
            BOOL updated = hypothesis.length && ![transcript isEqualToString:hypothesis];
            if (updated) transcript = hypothesis;
            if (result.isFinal || failure) {
                complete(token, transcript.length ? DictationFinal : DictationNoSpeech,
                         transcript.length ? transcript : @"No speech was recognized.");
            } else if (updated) {
                remuda_dictation_event(token, DictationPartial, transcript.UTF8String);
            }
        });
    }];
    [engine prepare];
    if (![engine startAndReturnError:&error]) {
        complete(token, DictationError, @"Could not start the microphone.");
        return;
    }
    remuda_dictation_event(token, DictationRecording, "");
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 60 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
        if (active == token) remuda_dictation_stop(token);
    });
}

static void authorize_speech(uint64_t token, BOOL granted) {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (active != token) return;
        if (!granted) {
            complete(token, DictationError, @"Allow microphone access in Settings to dictate.");
            return;
        }
        [SFSpeechRecognizer requestAuthorization:^(SFSpeechRecognizerAuthorizationStatus status) {
            dispatch_async(dispatch_get_main_queue(), ^{
                if (active != token) return;
                if (status == SFSpeechRecognizerAuthorizationStatusAuthorized) {
                    record(token);
                } else {
                    complete(token, DictationError, @"Allow speech recognition in Settings to dictate.");
                }
            });
        }];
    });
}

void remuda_dictation_start(uint64_t token, const char *locale) {
    cleanup();
    active = token;
    recognitionLocale = locale && *locale
        ? [NSLocale localeWithLocaleIdentifier:[NSString stringWithUTF8String:locale]]
        : NSLocale.currentLocale;
    backgroundObserver = [NSNotificationCenter.defaultCenter
        addObserverForName:UIApplicationDidEnterBackgroundNotification object:nil
                     queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *note) {
        (void)note;
        complete(token, DictationError, @"Recording stopped when Remuda moved to the background.");
    }];
    interruptionObserver = [NSNotificationCenter.defaultCenter
        addObserverForName:AVAudioSessionInterruptionNotification object:nil
                     queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *note) {
        if ([note.userInfo[AVAudioSessionInterruptionTypeKey] unsignedIntegerValue] == AVAudioSessionInterruptionTypeBegan) {
            complete(token, DictationError, @"The microphone was interrupted.");
        }
    }];
    if (@available(iOS 17.0, *)) {
        [AVAudioApplication requestRecordPermissionWithCompletionHandler:^(BOOL granted) {
            authorize_speech(token, granted);
        }];
    } else {
        // iOS 15 and 16 require the legacy API.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        [AVAudioSession.sharedInstance requestRecordPermission:^(BOOL granted) {
            authorize_speech(token, granted);
        }];
#pragma clang diagnostic pop
    }
}

void remuda_dictation_cancel(uint64_t token) {
    if (active == token) cleanup();
}
