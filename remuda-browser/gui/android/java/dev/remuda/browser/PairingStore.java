package dev.remuda.browser;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.util.Arrays;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

final class PairingStore {
    private static final String ALIAS = "remuda-dry-fit-profile-v1";
    private final SharedPreferences entries;
    private final SharedPreferences legacy;

    PairingStore(Context context) {
        entries = context.getSharedPreferences("browser-credentials", Context.MODE_PRIVATE);
        legacy = context.getSharedPreferences("paired-cluster", Context.MODE_PRIVATE);
    }

    synchronized byte[] read(String account) throws Exception {
        String record = entries.getString(account, null);
        if (record == null) return null;
        int separator = record.indexOf('.');
        if (separator < 0) throw new IOException("Invalid saved credential");
        byte[] iv = decode(record.substring(0, separator));
        return decrypt(account, iv, decode(record.substring(separator + 1)));
    }

    synchronized void write(String account, byte[] bytes) throws Exception {
        try {
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.ENCRYPT_MODE, storageKey(true));
            cipher.updateAAD(account.getBytes(StandardCharsets.UTF_8));
            String record = encode(cipher.getIV()) + "." + encode(cipher.doFinal(bytes));
            if (!entries.edit().putString(account, record).commit()) {
                throw new IOException("Could not save the credential");
            }
        } finally {
            Arrays.fill(bytes, (byte) 0);
        }
    }

    synchronized void remove(String account) throws IOException {
        if (!entries.edit().remove(account).commit()) {
            throw new IOException("Could not remove the credential");
        }
    }

    String legacyProfile() {
        return legacy.getString("profile", null);
    }

    synchronized byte[] legacyKey() throws Exception {
        String profile = legacyProfile();
        if (profile == null) return null;
        return decrypt(profile, decode(legacy.getString("iv", "")),
                decode(legacy.getString("key", "")));
    }

    private static byte[] decrypt(String account, byte[] iv, byte[] sealed) throws Exception {
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.DECRYPT_MODE, storageKey(false), new GCMParameterSpec(128, iv));
        cipher.updateAAD(account.getBytes(StandardCharsets.UTF_8));
        return cipher.doFinal(sealed);
    }

    private static SecretKey storageKey(boolean create) throws Exception {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        if (store.containsAlias(ALIAS)) return (SecretKey) store.getKey(ALIAS, null);
        if (!create) throw new IOException("Saved Android credential key is unavailable");
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(ALIAS,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return generator.generateKey();
    }

    private static String encode(byte[] bytes) {
        return Base64.encodeToString(bytes, Base64.NO_WRAP);
    }

    private static byte[] decode(String value) {
        return Base64.decode(value, Base64.NO_WRAP);
    }
}
