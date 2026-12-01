pub struct WalRecord{
    timestamp: u64,
    key: Vec<u8>,
    value: Vec<u8>,
}

impl WalRecord {
    pub fn new(
        timestamp: u64,
        key: Vec<u8>,
        value: Vec<u8>,
    ) -> Self {
        Self { timestamp, key, value }
    }

pub fn encode(&self) -> Result<Vec<u8>, String> {
    let key_len = u32::try_from(self.key.len())
        .map_err(|_| "Key is too large".to_string())?;

    let value_len = u32::try_from(self.value.len())
        .map_err(|_| "Value is too large".to_string())?;

    let record_size = 4usize
        .checked_add(8)
        .and_then(|n| n.checked_add(4))
        .and_then(|n| n.checked_add(self.key.len()))
        .and_then(|n| n.checked_add(4))
        .and_then(|n| n.checked_add(self.value.len()))
        .ok_or("Record size overflow")?;

    let record_size = u32::try_from(record_size)
        .map_err(|_| "Record is too large".to_string())?;

    let mut data = Vec::with_capacity(record_size as usize);

    data.extend_from_slice(&record_size.to_le_bytes());
    data.extend_from_slice(&self.timestamp.to_le_bytes());
    data.extend_from_slice(&key_len.to_le_bytes());
    data.extend_from_slice(&self.key);
    data.extend_from_slice(&value_len.to_le_bytes());
    data.extend_from_slice(&self.value);

    Ok(data)
}


pub fn decode(data: &[u8]) -> Result<Self, String> {
    // Step 1: Read the total record size.
    if data.len() < 4 {
        return Err("Incomplete record header".to_string());
    }

    let record_size = u32::from_le_bytes(
        data[0..4].try_into().unwrap()
    ) as usize;

    // Step 2: Validate record size.
    if record_size != data.len() {
        return Err("Record size mismatch".to_string());
    }

    // Minimum: size(4) + timestamp(8) + key_len(4) + value_len(4)
    if record_size < 20 {
        return Err("Invalid record size".to_string());
    }

    let mut offset = 4;

    // Step 3: Read timestamp.
    let timestamp = u64::from_le_bytes(
        data[offset..offset + 8].try_into().unwrap()
    );

    offset += 8;

    // Step 4: Read key length.
    let key_len = u32::from_le_bytes(
        data[offset..offset + 4].try_into().unwrap()
    ) as usize;

    offset += 4;

    // Step 5: Read key.
    let key_end = offset.checked_add(key_len)
        .ok_or("Key length overflow")?;

    if key_end > record_size {
        return Err("Key exceeds record boundary".to_string());
    }

    let key = data[offset..key_end].to_vec();
    offset = key_end;

    // Step 6: Read value length.
    let value_len_end = offset.checked_add(4)
        .ok_or("Value length offset overflow")?;

    if value_len_end > record_size {
        return Err("Missing value length".to_string());
    }

    let value_len = u32::from_le_bytes(
        data[offset..value_len_end].try_into().unwrap()
    ) as usize;

    offset = value_len_end;

    // Step 7: Read value.
    let value_end = offset.checked_add(value_len)
        .ok_or("Value length overflow")?;

    if value_end != record_size {
        return Err("Value length or record size mismatch".to_string());
    }

    let value = data[offset..value_end].to_vec();

    Ok(Self {
        timestamp,
        key,
        value,
    })
}

}